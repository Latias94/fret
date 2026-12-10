use std::sync::Arc;

use font_test_data::{AHEM, NOTOSERIFHEBREW_AUTOHINT_METRICS};
use fret_core::input::{KeyCode, KeyStroke, Modifiers, SeatId};
use fret_core::layout::{
    AvailableSpace, Direction, LayoutDirection, LayoutPass, Length, Size, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::{SemanticsFlags, SemanticsNode};
use fret_core::text::{
    Alignment, Blob, FontWeight, GenericFamily, ImePurpose, InlineBox, ResolvedTextStyle, RichText,
    TextDirection, TextLayoutCache, TextSpan, TextStyle, VerticalAlign,
};
use fret_core::{
    ChangeSource, CommitPolicy, DirtyFlags, EditPhase, InputEvent, NavDirection, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerId, Transform2d, TreeId, UiAction, UiTree, UiValue,
    WriteBinding,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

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

#[test]
fn rejecting_invalid_font_data_preserves_the_warmed_font_scope_and_glyphs() {
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(AHEM), 1);
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::Text("test".into()), NodeStyle::default());
    let key = (tree.id(), id);
    let style = TextStyle::default();
    let glyphs = cache
        .shape_glyph_runs(key, "test", resolved(&style), None, 1.0)
        .to_vec();
    let scope = cache.font_scope();
    assert_eq!(cache.register_font_bytes(b"broken font"), 0);
    assert_eq!(cache.font_scope(), scope);
    assert_eq!(
        cache.glyphs(key, "test", resolved(&style), None, 1.0),
        Some(glyphs.as_slice())
    );
}

fn setup() -> (TextLayoutCache, (TreeId, NodeId), TextStyle) {
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
    (cache, (tree.id(), node), TextStyle::default())
}

#[test]
fn changing_tabular_counters_reuse_proven_pen_advances() {
    let (mut cache, key, style) = setup();
    let numeric = style.with(|style| {
        style.wrap = false;
        style.tabular_nums = true;
    });
    // Explicit font features bypass the numeric fast path so the reference runs Parley.
    let reference = numeric.clone().with(|style| {
        style.tabular_nums = false;
        style.font_features.push((*b"tnum", 1));
    });
    let strings = ["-12.34 ms", "-90.78 ms", " 7.25 ms", "-19.05 ms"];
    let scale = 1.5;
    let glyphs = cache.shape_glyph_runs(key, strings[0], resolved(&numeric), None, scale);
    assert_eq!(glyphs.len(), strings[0].len());

    let (mut parley, reference_key, _) = setup();
    cache.track_reshapes(8);
    for value in [strings[1], strings[3]] {
        let expected =
            parley.shape_glyph_runs(reference_key, value, resolved(&reference), None, scale);
        let actual = cache.shape_glyph_runs(key, value, resolved(&numeric), None, scale);
        assert_eq!(actual, expected);
        for available in [AvailableSpace::MinContent, AvailableSpace::Definite(1000.0)] {
            assert_eq!(
                cache.measure_intrinsic(key, value, resolved(&numeric), available, scale),
                parley.measure_intrinsic(
                    reference_key,
                    value,
                    resolved(&reference),
                    available,
                    scale
                )
            );
        }
    }
    assert_eq!(cache.drain_reshapes().0.count(), 0);

    cache.shape_glyph_runs(key, strings[2], resolved(&numeric), None, scale);
    assert_eq!(cache.drain_reshapes().0.count(), 1);
}

#[test]
fn short_public_labels_share_one_shape_across_roots_and_keep_distinct_widths() {
    let (mut cache, first, style) = setup();
    let mut tree = UiTree::new();
    let second = (tree.id(), tree.spawn(NodeKind::Box, NodeStyle::default()));
    let style = resolved(&style);
    cache.track_reshapes(8);
    let wide = cache
        .shape_glyph_runs(first, "Auto px", style, Some(128.0), 1.0)
        .to_vec();
    let narrow = cache.shape_glyph_runs(second, "Auto px", style, Some(70.0), 1.0);
    assert_eq!(narrow[0].y, wide[0].y);
    assert!(narrow.last().unwrap().y > wide.last().unwrap().y);
    assert_eq!(
        cache.glyphs(first, "Auto px", style, Some(128.0), 1.0),
        Some(wide.as_slice())
    );
    assert_eq!(cache.drain_reshapes().0.collect::<Vec<_>>(), [first]);

    cache.font_collection_mut();
    cache.shape_glyph_runs(second, "Auto px", style, Some(128.0), 1.0);
    assert_eq!(cache.drain_reshapes().0.collect::<Vec<_>>(), [second]);
}

#[test]
fn starting_text_editing_keeps_the_initial_selection_dirty_for_a11y() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Text("a🦀".into()), NodeStyle::default());
    tree.clear_dirty();
    let mut cursor = tree.subscribe_a11y();

    assert_eq!(tree.selected_range_utf16(node), None);
    tree.set_text_editing(node, true);
    assert_eq!(
        tree.selected_range_utf16(node),
        Some(fret_core::Utf16Range::new(3, 3))
    );
    assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT | DirtyFlags::A11Y);
    tree.clear_dirty();
    assert!(
        cursor
            .pull(&tree)
            .unwrap()
            .eq([(node, fret_core::semantics::A11yChange::Full,)])
    );
    tree.set_text_editing(node, true);
    assert!(!cursor.has_pending(&tree));
    assert!(tree.dirty_nodes().is_empty());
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
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
        }),
    );
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let style = TextStyle::default();
    let tree_id = tree.id();
    let key = (tree_id, node);
    let min = cache.measure_intrinsic(key, text, resolved(&style), AvailableSpace::MinContent, 1.0);
    let max = cache.measure_intrinsic(key, text, resolved(&style), AvailableSpace::MaxContent, 1.0);
    assert_eq!(min.0, 32.0);
    assert_eq!(max.0, 128.0);
    assert!(min.1 > max.1 && max.1 > 0.0);

    tree.layout(
        LayoutPass::new(ViewportMetrics::new([100.0, 100.0])).with_measure(
            &mut |id, kind, style, known, available| {
                let NodeKind::Text(text) = kind else {
                    return Size::ZERO;
                };
                let probe = known
                    .width
                    .map(AvailableSpace::Definite)
                    .unwrap_or(available.width);
                let (width, height) =
                    cache.measure_intrinsic((tree_id, id), text.as_str(), style, probe, 1.0);
                Size { width, height }
            },
        ),
    );
    let bounds = tree.bounds(node).unwrap();
    assert_eq!((bounds.width, bounds.height), (40.0, min.1));
    assert!(
        cache
            .glyphs(key, text, resolved(&style), Some(40.0), 1.0)
            .is_none()
    );

    let glyphs = cache.shape_glyph_runs(key, text, resolved(&style), Some(40.0), 1.0);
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
    assert!(tree.node_mut(rem).is_ok_and(|mut node| {
        node.apply_property("font-size", &UiValue::Length(Length::Rem(1.5)))
    }));
    let mut style = TextStyle::default();
    assert!(style.apply_property("font-size", &UiValue::I64(9)));
    tree.node_mut(pixels)
        .and_then(|mut node| node.set_text_style(Some(style)))
        .unwrap();
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut list = DrawList::new();
    let mut view = ViewportMetrics::new([180.0, 80.0]);
    let tree_id = tree.id();

    for (root_font_size, font_size) in [(12.0, 18), (20.0, 30)] {
        view.root_font_size = root_font_size;
        tree.layout(
            LayoutPass::new(view).with_measure(&mut |node, kind, style, _, available| {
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
                let (width, height) = cache.measure_intrinsic(
                    (tree_id, node),
                    text.as_str(),
                    style,
                    available.width,
                    1.0,
                );
                Size { width, height }
            }),
        );
        assert_eq!(tree.bounds(rem).unwrap().width, 2.0 * f32::from(font_size));
        assert_eq!(tree.bounds(pixels).unwrap().width, 18.0);
        extract_draw_list(
            &tree,
            rem,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        assert_eq!(list.glyphs()[0].key.size_px_q4, font_size * 16);
        tree.clear_dirty();
    }
}

#[test]
fn text_measure_and_paint_resolve_layout_direction_and_inherited_locale() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Ltr, Some("es".into()));
    let node = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(60.0);
            style.direction = LayoutDirection::Rtl;
        }),
    );
    let locale = UiValue::Str("ar-SA".into());
    assert!(tree.node_mut(node).is_ok_and(|mut node| {
        node.apply_property("text-direction", &UiValue::Str("inherit".into()))
    }));
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("locale", &locale))
    );
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("wrap", &UiValue::Bool(false)))
    );
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut list = DrawList::new();
    let view = ViewportMetrics::new([120.0, 120.0]);
    let tree_id = tree.id();
    for expected in ["ar-SA", "es"] {
        if expected == "es" {
            assert!(
                tree.node_mut(node)
                    .is_ok_and(|mut node| node.apply_property("locale", &UiValue::Null))
            );
            assert_eq!(
                tree.dirty_flags(node),
                DirtyFlags::LAYOUT | DirtyFlags::PAINT
            );
        }
        tree.layout(
            LayoutPass::new(view).with_measure(&mut |id, kind, style, _, space| {
                assert_eq!(style.direction, TextDirection::Rtl);
                assert_eq!(style.locale.map(|locale| locale.as_str()), Some(expected));
                let NodeKind::Text(text) = kind else {
                    return Size::ZERO;
                };
                let (width, height) =
                    cache.measure_intrinsic((tree_id, id), text.as_str(), style, space.width, 1.0);
                Size { width, height }
            }),
        );
        extract_draw_list(
            &tree,
            node,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        assert_eq!(list.glyphs()[0].x, tree.bounds(node).unwrap().x + 44.0);
        tree.clear_dirty();
    }
    assert_eq!(tree.text_style(node).unwrap().locale, None);
    assert!(
        !tree
            .node_mut(node)
            .is_ok_and(|mut node| node.apply_property("locale", &UiValue::Null))
    );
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

fn text_input(tree: &mut UiTree, text: &str) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(text.into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(id, Some(Default::default()));
    tree.set_focus(Some(id));
    id
}

#[test]
fn canonical_layout_remeasures_with_new_fonts_and_exposes_prepaint_geometry() {
    use fret_core::layout::LayoutPass;
    use fret_render::FontResolver;

    let mut tree = UiTree::new();
    let mut cache = TextLayoutCache::new();
    let root = text_input(&mut tree, "AA AA AA");
    tree.set_text_input(
        root,
        Some(fret_core::text::TextEditConfig::default().with(|config| config.multiline = true)),
    );
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(40.0)))
        .unwrap();
    let metrics = ViewportMetrics::new([180.0, 140.0]);
    tree.layout(LayoutPass::new(metrics).with_text(&mut cache, 1.25));
    let empty_font_height = tree.bounds(root).unwrap().height;
    tree.clear_dirty();

    assert_eq!(cache.register_font_bytes(AHEM), 1);
    let custom_probes = std::cell::Cell::new(0);
    tree.layout(
        LayoutPass::new(metrics)
            .with_text(&mut cache, 1.25)
            .with_measure(&mut |_, _, _, _, _| {
                custom_probes.set(custom_probes.get() + 1);
                Size {
                    width: 100.0,
                    height: 100.0,
                }
            }),
    );
    let bounds = tree.bounds(root).unwrap();
    assert_eq!(bounds.width, 40.0);
    assert!(bounds.height > empty_font_height);
    assert_eq!(custom_probes.get(), 0);
    assert_eq!(cache.semantic_lines(&tree, root).count(), 3);
    assert!(
        cache.resolve_font(0).is_none(),
        "geometry alone should not extract glyphs"
    );

    let range = fret_core::Utf16Range::new(6, 7);
    let selection = tree
        .bounds_for_range_utf16(root, range, &mut cache)
        .unwrap();
    assert!(selection.y > 20.0);
    assert_eq!(
        tree.char_index_for_point_utf16(root, [selection.x + 1.0, selection.y + 1.0], &mut cache),
        Some(6)
    );
    assert!(tree.ime_query(root, &mut cache).unwrap().cursor_area.y > 20.0);

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        1.25,
        &mut list,
    );
    assert!(!list.glyphs().is_empty());
    let source = cache.resolve_font(list.glyphs()[0].key.font_id).unwrap();
    assert_eq!(source.data, AHEM);
}

#[test]
fn caller_measure_runs_for_non_text_geometry_and_keeps_known_dimensions() {
    use fret_core::layout::LayoutPass;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.width = Length::Px(70.0)),
    );
    let mut text = TextLayoutCache::new();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([120.0, 100.0]))
            .with_text(&mut text, 1.0)
            .with_measure(&mut |id, _, _, known, _| {
                assert_eq!(id, root);
                assert!(known.width.is_none_or(|width| width == 70.0));
                Size {
                    width: 999.0,
                    height: 34.0,
                }
            }),
    );
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 70.0, 34.0)));
}

#[test]
fn empty_editor_caret_and_ime_bounds_use_the_resolved_font_size() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "");
    let _ = tree
        .node_mut(id)
        .is_ok_and(|mut node| node.apply_property("font-size", &UiValue::F64(22.0)));
    let _ = tree
        .node_mut(id)
        .is_ok_and(|mut node| node.apply_property("padding-left", &UiValue::I64(3)));
    let _ = tree
        .node_mut(id)
        .is_ok_and(|mut node| node.apply_property("padding-top", &UiValue::I64(4)));
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 100.0])));
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 15.0, 120.0, 64.0)))
        .unwrap();
    let mut cache = TextLayoutCache::new();
    let query = tree.ime_query(id, &mut cache).unwrap();
    assert_eq!(query.node, id);
    assert_eq!(query.purpose, ImePurpose::Normal);
    assert_eq!(query.marked_range_utf16, None);
    assert_eq!(query.cursor_area, Rect::new(13.0, 39.0, 1.0, 22.0));

    let mut out = DrawList::new();
    extract_draw_list(&tree, id, &mut cache, &mut PaintCache::new(), 2.0, &mut out);
    let rect = tree
        .bounds_for_range_utf16(id, fret_core::Utf16Range::new(0, 0), &mut cache)
        .unwrap();
    assert_eq!((rect.x, rect.y, rect.height), (13.0, 39.0, 22.0));
    assert!(rect.width > 0.0);
    assert_eq!(tree.ime_query(id, &mut cache).unwrap().cursor_area, rect);
    assert!(
        out.commands()
            .iter()
            .any(|cmd| { matches!(cmd, DrawCmd::SdfQuad { bounds, .. } if bounds.height == 22.0) })
    );
}

#[test]
fn ime_query_clips_caret_and_marked_text_in_surface_logical_pixels() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
        }),
    );
    let id = text_input(&mut tree, "A");
    tree.append_child(root, id).unwrap();
    assert!(tree.set_focus_in(root, id));
    let _ = tree
        .node_mut(id)
        .is_ok_and(|mut node| node.apply_property("wrap", &UiValue::Bool(false)));
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 34.0, 80.0, 6.0)))
        .unwrap();
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 4.0, 32.0, 60.0)))
        .unwrap();
    tree.node_mut(id)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [5.0, 6.0],
                ..Default::default()
            })
        })
        .unwrap();
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut out = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        2.0,
        &mut out,
    );
    assert_eq!(
        tree.ime_query(root, &mut cache).unwrap().cursor_area,
        Rect::new(31.0, 34.0, 1.0, 6.0)
    );

    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "BC".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(0, 0)),
        },
        Default::default(),
    );
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        2.0,
        &mut out,
    );
    let query = tree.ime_query(root, &mut cache).unwrap();
    assert_eq!(
        query.marked_range_utf16,
        Some(fret_core::Utf16Range::new(1, 3))
    );
    assert_eq!(query.cursor_area, Rect::new(31.0, 34.0, 16.0, 6.0));
}

#[test]
fn ime_and_clipboard_require_focus_and_active_editing() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "abc");
    let assert_blocked = |tree: &mut UiTree| {
        assert!(tree.ime_query(id, &mut TextLayoutCache::new()).is_none());
        assert_eq!(tree.copy_selection(id), None);
        assert_eq!(tree.cut_selection(id, ChangeSource::Keyboard), None);
        assert!(!tree.paste_text(id, "changed", ChangeSource::Keyboard));
    };

    tree.set_text_editing(id, false);
    assert_eq!(tree.focused(), Some(id));
    assert!(tree.set_text_selection_utf16(id, [0, 3]));
    assert_blocked(&mut tree);

    tree.set_focus(None);
    tree.set_text_editing(id, true);
    assert!(tree.is_text_editing(id));
    assert_blocked(&mut tree);
    assert_eq!(tree.text_edit(id).unwrap().draft(), "abc");
}

#[test]
fn clipboard_replaces_selection_through_the_binding_with_the_given_source() {
    use ChangeSource::{Keyboard, Programmatic};

    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "A😀B");
    let path = PathId(7);
    tree.set_write_bindings(
        id,
        &[(
            "value".into(),
            WriteBinding {
                path,
                commit: CommitPolicy::Change,
            },
        )],
    );
    assert_eq!(tree.copy_selection(id), None);
    assert_eq!(tree.cut_selection(id, Keyboard), None);
    assert!(tree.set_text_selection_utf16(id, [3, 1]));
    assert_eq!(tree.copy_selection(id), Some("😀"));
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(tree.cut_selection(id, Keyboard).as_deref(), Some("😀"));
    assert_eq!(tree.text_edit(id).unwrap().draft(), "AB");
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(1, 1))
    );
    assert!(tree.set_text_selection_utf16(id, [1, 2]));
    assert!(tree.paste_text(id, "界", Programmatic));
    assert_eq!(tree.text_edit(id).unwrap().draft(), "A界");
    let actions: Vec<_> = tree.drain_actions().collect();
    assert_eq!(actions.len(), 2);
    for (action, (text, kind)) in actions
        .iter()
        .zip([("AB", Keyboard), ("A界", Programmatic)])
    {
        assert!(
            matches!(action, UiAction::SetPath { source, path: target, mode: fret_core::EditMode::Absolute(value),
            phase: EditPhase::Commit, source_kind, seat: SeatId::PRIMARY, surface, channel: None, .. }
            if *source == id && *surface == tree.surface_origin(id) && *target == path && *source_kind == kind && value.as_str() == Some(text))
        );
    }
}

#[test]
fn secret_editor_uses_password_ime_and_only_accepts_clipboard_input() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "secret");
    tree.node_mut(id)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
            })))
        })
        .unwrap();
    assert_eq!(
        tree.ime_query(id, &mut TextLayoutCache::new())
            .unwrap()
            .purpose,
        ImePurpose::Password
    );
    assert!(tree.set_text_selection_utf16(id, [0, 6]));
    assert_eq!(tree.copy_selection(id), None);
    assert_eq!(tree.cut_selection(id, ChangeSource::Keyboard), None);
    assert_eq!(tree.text_edit(id).unwrap().draft(), "secret");
    assert!(tree.paste_text(id, "new", ChangeSource::Keyboard));
    assert_eq!(tree.text_edit(id).unwrap().draft(), "new");
}

fn key(tree: &mut UiTree, id: NodeId, key: KeyCode, modifiers: Modifiers) {
    assert!(
        tree.dispatch(
            id,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, modifiers),
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
}

#[test]
fn cjk_ime_replaces_a_utf16_selection_and_cancels_another_composition() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "漢😀字");
    let binding = WriteBinding {
        path: PathId(7),
        commit: CommitPolicy::Change,
    };
    tree.set_write_bindings(id, &[("value".into(), binding)]);
    assert!(!tree.set_text_selection_utf16(id, [2, 3]));
    assert!(tree.set_text_selection_utf16(id, [1, 3]));
    assert_eq!(
        tree.text_for_range_utf16(id, fret_core::Utf16Range::new(1, 3)),
        Some("😀")
    );
    assert_eq!(
        tree.text_for_range_utf16(id, fret_core::Utf16Range::new(2, 3)),
        None
    );

    let preedit = |text: &str, selection_utf16| InputEvent::ImePreedit {
        text: text.into(),
        selection_utf16,
    };
    let _ = tree.dispatch(
        id,
        preedit("ni", Some(fret_core::Utf16Range::new(0, 2))),
        Default::default(),
    );
    assert!(!tree.paste_text(id, "external", ChangeSource::Keyboard));
    let _ = tree.dispatch(
        id,
        preedit("你好😀", Some(fret_core::Utf16Range::new(2, 4))),
        Default::default(),
    );
    assert_eq!(
        tree.marked_range_utf16(id),
        Some(fret_core::Utf16Range::new(1, 5))
    );
    assert_eq!(
        tree.ime_query(id, &mut TextLayoutCache::new())
            .unwrap()
            .marked_range_utf16,
        Some(fret_core::Utf16Range::new(1, 5))
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(3, 5))
    );
    assert_eq!(tree.copy_selection(id), None);
    assert_eq!(tree.cut_selection(id, ChangeSource::Keyboard), None);
    assert_eq!(
        tree.text_for_range_utf16(id, fret_core::Utf16Range::new(0, 6)),
        Some("漢你好😀字")
    );
    assert!(!tree.replace_text_in_range_utf16(
        id,
        id,
        fret_core::Utf16Range::new(1, 5),
        "external",
        ChangeSource::Programmatic
    ));
    assert!(
        !tree
            .node_mut(id)
            .is_ok_and(|mut node| node.apply_property("value", &UiValue::Str("漢😀字".into())))
    );
    assert!(tree.drain_actions().next().is_none());

    let epoch = tree.text_ime_epoch(id).unwrap();
    key(&mut tree, id, KeyCode::Escape, Modifiers::default());
    assert_eq!(tree.marked_range_utf16(id), None);
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(1, 3))
    );
    assert_eq!(tree.copy_selection(id), Some("😀"));
    assert_eq!(tree.text_edit(id).unwrap().draft(), "漢😀字");
    assert!(tree.text_ime_epoch(id).unwrap() > epoch);
    assert!(tree.wants_keyboard(id));
    assert!(tree.drain_actions().next().is_none());

    let _ = tree.dispatch(id, preedit("北京", None), Default::default());
    let _ = tree.dispatch(
        id,
        InputEvent::TextCommit("北京".into()),
        Default::default(),
    );
    assert_eq!(tree.marked_range_utf16(id), None);
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(3, 3))
    );
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { source, path,
        mode: fret_core::EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard,
        seat: SeatId::PRIMARY, surface, channel: None, .. }] if *source == id && *surface == tree.surface_origin(id) && *path == binding.path && value.as_str() == Some("漢北京字"))
    );
}

#[test]
fn external_edit_replaces_preedit_without_leaving_stale_utf16_ranges_or_rollback() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "abc");
    assert!(tree.set_text_selection_utf16(id, [1, 2]));
    let epoch = tree.text_ime_epoch(id).unwrap();
    assert!(
        tree.dispatch(
            id,
            InputEvent::ImePreedit {
                text: "長い仮名".into(),
                selection_utf16: None
            },
            Default::default(),
        )
        .consumed
    );
    tree.node_mut(id)
        .and_then(|mut node| node.set_text("éz"))
        .unwrap();
    assert!(tree.text_ime_epoch(id).unwrap() > epoch);
    assert_eq!(
        tree.ime_query(id, &mut TextLayoutCache::new())
            .unwrap()
            .marked_range_utf16,
        None
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(0, 1))
    );
    assert!(
        !tree
            .dispatch(id, InputEvent::TextCommit("遅".into()), Default::default(),)
            .consumed
    );
    assert!(tree.paste_text(id, "new", ChangeSource::Keyboard));
    key(&mut tree, id, KeyCode::Escape, Modifiers::default());
    assert_eq!(tree.text_edit(id).unwrap().draft(), "éz");
}

#[test]
fn external_set_text_matching_active_preedit_clears_stale_undo() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "");
    tree.set_shortcut_platform(fret_core::input::ShortcutPlatform::Control);
    assert!(tree.paste_text(id, "abcd", ChangeSource::Keyboard));
    assert!(tree.set_text_selection_utf16(id, [0, 4]));
    assert!(
        tree.dispatch(
            id,
            InputEvent::ImePreedit {
                text: "界".into(),
                selection_utf16: None,
            },
            Default::default(),
        )
        .consumed
    );
    assert_eq!(tree.text_edit(id).unwrap().draft(), "界");
    let epoch = tree.text_ime_epoch(id).unwrap();
    tree.node_mut(id).unwrap().set_text("界").unwrap();
    assert_ne!(tree.text_ime_epoch(id), Some(epoch));
    assert_eq!(tree.marked_range_utf16(id), None);

    key(
        &mut tree,
        id,
        KeyCode::Character("z".into()),
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(tree.text_edit(id).unwrap().draft(), "界");
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(0, 1))
    );
}

#[test]
fn external_formatting_preserves_selection_and_retires_a_commit_after_empty_preedit() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "abcde");
    tree.set_write_bindings(
        id,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Change,
            },
        )],
    );
    assert!(tree.set_text_selection_utf16(id, [4, 2]));
    for text in ["仮名", ""] {
        assert!(
            tree.dispatch(
                id,
                InputEvent::ImePreedit {
                    text: text.into(),
                    selection_utf16: None
                },
                Default::default(),
            )
            .consumed
        );
    }
    let epoch = tree.text_ime_epoch(id).unwrap();
    for changed in [true, false] {
        assert_eq!(
            tree.node_mut(id)
                .unwrap()
                .apply_property("value", &UiValue::from("ABCDE")),
            changed
        );
        assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 2);
        assert_eq!(tree.copy_selection(id), Some("CD"));
    }
    assert_eq!(tree.text_ime_epoch(id), Some(epoch + 1));
    assert!(
        !tree
            .dispatch(id, InputEvent::TextCommit("遅".into()), Default::default())
            .consumed
    );
    tree.resume_text_ime(id, id);
    assert!(
        tree.dispatch(id, InputEvent::TextCommit("新".into()), Default::default())
            .consumed
    );
    assert_eq!(tree.text_edit(id).unwrap().draft(), "AB新E");
}

#[test]
fn horizontal_navigation_uses_the_rtl_paragraph_before_layout() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "אבג");
    assert!(tree.set_text_selection_utf16(id, [1; 2]));
    key(
        &mut tree,
        id,
        KeyCode::Arrow(NavDirection::Left),
        Modifiers::default(),
    );
    assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 2);
    assert!(tree.set_text_selection_utf16(id, [0, 2]));
    key(
        &mut tree,
        id,
        KeyCode::Arrow(NavDirection::Right),
        Modifiers::default(),
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(0, 0))
    );
}

#[test]
fn editor_moves_by_grapheme_word_and_line_and_exposes_surface_geometry() {
    let mut tree = UiTree::new();
    let id = text_input(&mut tree, "A 👩‍🚀 B\nCD");
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 15.0, 220.0, 80.0)))
        .unwrap();
    tree.node_mut(id)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [5.0, 10.0],
                ..Default::default()
            })
        })
        .unwrap();
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let mut out = DrawList::new();
    extract_draw_list(&tree, id, &mut cache, &mut PaintCache::new(), 2.0, &mut out);

    let _ = tree.set_text_selection_utf16(id, [7, 7]);
    cache.refresh_editor(&mut tree, id, id).unwrap();
    key(
        &mut tree,
        id,
        KeyCode::Arrow(NavDirection::Left),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(2, 7))
    );
    key(&mut tree, id, KeyCode::Backspace, Modifiers::default());
    assert_eq!(tree.text_edit(id).unwrap().draft(), "A  B\nCD");
    key(
        &mut tree,
        id,
        KeyCode::Arrow(NavDirection::Right),
        Modifiers::PRIMARY,
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(4, 4))
    );

    cache.refresh_editor(&mut tree, id, id).unwrap();
    key(
        &mut tree,
        id,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers::default(),
    );
    assert!(tree.selected_range_utf16(id).unwrap().start >= 5);
    key(&mut tree, id, KeyCode::Home, Modifiers::default());
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(5, 5))
    );
    let rect = tree
        .bounds_for_range_utf16(id, fret_core::Utf16Range::new(5, 6), &mut cache)
        .unwrap();
    assert!((rect.x - 15.0).abs() < 0.01 && rect.y > 25.0 && rect.width > 0.0 && rect.height > 0.0);
    assert_eq!(
        tree.char_index_for_point_utf16(id, [rect.x + 1.0, rect.y + 1.0], &mut cache),
        Some(5)
    );

    let point = [rect.x + 1.0, rect.y + 1.0];
    let _ = tree.dispatch(
        id,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [point[0], point[1]],
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        id,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [30.0, 0.0],
            point: [point[0] + 30.0, point[1]],
        },
        Default::default(),
    );
    assert_eq!(
        tree.selected_range_utf16(id),
        Some(fret_core::Utf16Range::new(5, 7))
    );
    extract_draw_list(&tree, id, &mut cache, &mut PaintCache::new(), 2.0, &mut out);
    assert!(
        out.commands()
            .iter()
            .any(|op| matches!(op, DrawCmd::SdfQuad { fill, .. } if fill.a == 0.25))
    );
}

#[test]
fn rich_text_measures_and_paints_span_style_and_a_native_inline_box() {
    let mut tree = UiTree::new();
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let id = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: "A\u{fffc}B".into(),
            spans: vec![
                TextSpan {
                    range: 0..1,
                    color: Some(red),
                    weight: Some(FontWeight::BOLD),
                    size: Some(24.0),
                    underline: true,
                    ..Default::default()
                },
                TextSpan {
                    range: 0..1,
                    color: Some(blue),
                    weight: None,
                    size: None,
                    underline: false,
                    ..Default::default()
                },
                TextSpan {
                    range: 4..5,
                    color: Some(red),
                    weight: None,
                    size: None,
                    underline: false,
                    ..Default::default()
                },
            ],
            inline_boxes: vec![InlineBox {
                id: 42,
                index: 1,
                width: 30.0,
                height: 12.0,
                baseline: None,
                vertical_align: VerticalAlign::default(),
            }],
        })),
        NodeStyle::default(),
    );
    let mut cache = TextLayoutCache::new();
    register_ahem(&mut cache);
    let tree_id = tree.id();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([140.0, 80.0])).with_measure(
            &mut |id, kind, style, _, _| {
                let (width, height) = cache.measure_intrinsic(
                    (tree_id, id),
                    kind.text_content().unwrap(),
                    style,
                    AvailableSpace::MaxContent,
                    2.0,
                );
                Size { width, height }
            },
        ),
    );
    assert_eq!(tree.bounds(id).unwrap().width, 24.0 + 30.0 + 16.0);
    {
        let mut inline = cache.inline_boxes(&tree, id);
        let (slot, bounds) = inline.next().unwrap();
        assert_eq!(
            (slot, bounds.x, bounds.width, bounds.height),
            (42, 24.0, 30.0, 12.0)
        );
        assert!(inline.next().is_none());
    }
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        id,
        &mut cache,
        &mut PaintCache::new(),
        2.0,
        &mut list,
    );
    let runs: Vec<_> = list
        .commands()
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::GlyphRun { color, .. } => Some(*color),
            _ => None,
        })
        .collect();
    assert_eq!(runs, [blue, red]);
    assert_eq!(list.glyphs()[0].key.size_px_q4, 24 * 2 * 16);
    assert_eq!(list.glyphs()[1].x, 54.0);
    assert!(
        list.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == blue))
    );
}

#[test]
fn read_only_text_allows_selection_and_copy_without_any_edit_path() {
    let mut tree = UiTree::new();
    let field = text_input(&mut tree, "A😀B");
    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::READ_ONLY;
            })))
        })
        .unwrap();
    tree.set_text_editing(field, true);
    assert!(!tree.is_text_editing(field));
    let source = ChangeSource::Keyboard;
    assert!(tree.set_text_selection_utf16(field, [1, 3]));
    assert_eq!(tree.copy_selection(field), Some("😀"));
    assert!(tree.cut_selection(field, source).is_none());
    assert!(!tree.paste_text(field, "C", source));
    assert!(!tree.replace_text_in_range_utf16(
        field,
        field,
        fret_core::Utf16Range::new(1, 3),
        "X",
        source
    ));
    assert!(tree.ime_query(field, &mut TextLayoutCache::new()).is_none());
    let _ = tree.dispatch(
        field,
        InputEvent::ImePreedit {
            text: "中".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        field,
        InputEvent::TextCommit("漢".into()),
        Default::default(),
    );
    assert!(
        !tree
            .dispatch(
                field,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Backspace, Modifiers::default()),
                    repeat: false,
                },
                Default::default()
            )
            .consumed
    );
    assert!(tree.marked_range_utf16(field).is_none());
    assert_eq!(tree.text_edit(field).unwrap().draft(), "A😀B");
    assert!(tree.pending_actions().is_empty());
    key(
        &mut tree,
        field,
        KeyCode::Arrow(fret_core::NavDirection::Right),
        Modifiers::default(),
    );
    assert_eq!(
        tree.selected_range_utf16(field),
        Some(fret_core::Utf16Range::new(3, 3))
    );
}

#[test]
fn read_only_editor_paints_focus_and_ignores_pointer_selection_when_unfocused_or_trapped() {
    use fret_core::behaviors::FocusScope;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let field = text_input(&mut tree, "ABCD");
    tree.append_child(root, field).unwrap();
    assert!(tree.set_focus_in(root, field));
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 200.0, 80.0)))
        .unwrap();
    tree.node_mut(field)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 90.0, 24.0)))
        .unwrap();
    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::READ_ONLY;
            })))
        })
        .unwrap();
    let (mut cache, _, _) = setup();
    let mut list = DrawList::new();
    for (selection, expected_alpha) in [([1, 3], 0.25), ([1, 1], 1.0)] {
        assert!(tree.set_text_selection_utf16(field, selection));
        extract_draw_list(
            &tree,
            root,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        assert!(
            list.commands().iter().any(
                |cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if fill.a == expected_alpha)
            )
        );
    }

    let trap = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trapped = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, trap).unwrap();
    tree.append_child(trap, trapped).unwrap();
    tree.set_focus(Some(trapped));
    tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    let click = |tree: &mut UiTree| {
        for pressed in [true, false] {
            let phase = if pressed {
                fret_core::input::PointerPhase::Down
            } else {
                fret_core::input::PointerPhase::Up
            };
            let _ = tree.dispatch(
                root,
                phase(PointerButton::Primary).at(PointerId::Mouse, [2.0, 2.0]),
                Default::default(),
            );
        }
    };
    assert_eq!(
        tree.char_index_for_point_utf16(field, [2.0, 2.0], &mut cache),
        Some(0)
    );
    click(&mut tree);
    assert_eq!(tree.focused(), Some(trapped));
    assert_eq!(
        tree.selected_range_utf16(field),
        Some(fret_core::Utf16Range::new(1, 1))
    );

    tree.set_focus(None);
    tree.node_mut(field)
        .and_then(|mut node| node.edit_style(|style| style.focus_mode = fret_core::FocusMode::None))
        .unwrap();
    click(&mut tree);
    assert_eq!(tree.focused(), None);
    assert_eq!(
        tree.selected_range_utf16(field),
        Some(fret_core::Utf16Range::new(1, 1))
    );
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(
        list.commands()
            .iter()
            .all(|cmd| !matches!(cmd, DrawCmd::SdfQuad { .. }))
    );
}

#[test]
fn reparenting_under_read_only_cancels_the_edit_without_blur_commit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let read_only = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = text_input(&mut tree, "original");
    let background = tree.spawn(NodeKind::Text("original".into()), NodeStyle::default());
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, editor).unwrap();
    tree.append_child(branch, background).unwrap();
    assert!(tree.set_focus_in(root, editor));
    tree.append_child(root, read_only).unwrap();
    tree.node_mut(read_only)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::READ_ONLY;
            })))
        })
        .unwrap();
    for (id, path) in [(editor, 1), (background, 2)] {
        tree.set_write_bindings(
            id,
            &[(
                "value".into(),
                WriteBinding {
                    path: PathId(path),
                    commit: CommitPolicy::Blur,
                },
            )],
        );
    }
    tree.set_text_editing(background, true);
    assert!(tree.replace_text_in_range_utf16(
        root,
        background,
        fret_core::Utf16Range::new(8, 8),
        " background draft",
        ChangeSource::Programmatic
    ));
    assert!(tree.paste_text(root, " draft", ChangeSource::Keyboard));
    tree.append_child(read_only, branch).unwrap();
    assert_eq!(tree.focused(), Some(editor));
    for id in [editor, background] {
        assert!(!tree.is_text_editing(id));
        assert_eq!(tree.kind(id), Some(&NodeKind::Text("original".into())));
    }
    assert!(tree.ime_query(root, &mut TextLayoutCache::new()).is_none());
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn unfocused_programmatic_edits_cancel_when_ancestry_becomes_unavailable() {
    use fret_core::semantics::{SemanticsFlags as F, SemanticsNode};
    for flag in [F::READ_ONLY, F::DISABLED, F::HIDDEN] {
        for reparent in [false, true] {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, NodeStyle::default());
            let blocked = tree.spawn(NodeKind::Box, NodeStyle::default());
            let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
            let editor = tree.spawn(NodeKind::Text("original".into()), NodeStyle::default());
            tree.append_child(root, blocked).unwrap();
            tree.append_child(if reparent { root } else { blocked }, branch)
                .unwrap();
            tree.append_child(branch, editor).unwrap();
            tree.set_text_editing(editor, true);
            assert_eq!(tree.focused(), None);
            assert!(tree.replace_text_in_range_utf16(
                root,
                editor,
                fret_core::Utf16Range::new(0, 8),
                "draft",
                ChangeSource::Programmatic
            ));
            tree.node_mut(blocked)
                .and_then(|mut node| {
                    node.set_semantics(Some(SemanticsNode::default().with(|node| {
                        node.flags = flag;
                    })))
                })
                .unwrap();
            if reparent {
                assert!(tree.is_text_editing(editor));
                tree.append_child(blocked, branch).unwrap();
            }
            assert!(!tree.is_text_editing(editor));
            assert_eq!(tree.kind(editor), Some(&NodeKind::Text("original".into())));
        }
    }
}
#[test]
fn new_text_cache_only_uses_registered_fonts_even_with_system_font_support() {
    let mut cache = TextLayoutCache::new();
    assert!(cache.font_collection_mut().family_names().next().is_none());
}
