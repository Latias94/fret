use std::sync::Arc;

use font_test_data::{AHEM, NOTOSERIF_AUTOHINT_SHAPING, NOTOSERIFHEBREW_AUTOHINT_METRICS};
use fret_core::layout::{AvailableSpace, Direction, LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{
    InlineBox, RichText, TextEditConfig, TextLayoutCache, TextStyle, VerticalAlign,
};
use fret_core::{NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::{DrawCmd, DrawList};

fn font_cache(bytes: &[u8]) -> TextLayoutCache {
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(bytes), 1);
    cache
}

fn text_node(tree: &mut UiTree, value: &str, width: f32) -> NodeId {
    tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| style.width = Length::Px(width)),
    )
}

fn solve(tree: &mut UiTree, cache: &mut TextLayoutCache) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(cache, 1.0));
}

#[test]
fn line_height_and_letter_spacing_update_measurement_and_glyph_positions() {
    let mut tree = UiTree::new();
    let node = text_node(&mut tree, "AA\nAA", 100.0);
    let mut cache = font_cache(AHEM);
    let mut draw = DrawList::new();
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs()[1].x - draw.glyphs()[0].x, 16.0);
    assert_eq!(tree.bounds(node).unwrap().height, 32.0);

    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("line-height", &UiValue::I64(24)))
    );
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("letter-spacing", &UiValue::F64(4.0)))
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut cache, 2.0));
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        2.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs()[1].x - draw.glyphs()[0].x, 20.0);
    assert_eq!(draw.glyphs()[2].y - draw.glyphs()[0].y, 24.0);
    assert_eq!(tree.bounds(node).unwrap().height, 48.0);
}

#[test]
fn italic_uses_parleys_font_synthesis_when_the_font_has_only_a_regular_face() {
    let mut cache = font_cache(ttf_noto_sans::REGULAR);
    let mut tree = UiTree::new();
    let node = text_node(&mut tree, "Aa", 100.0);
    let mut draw = DrawList::new();
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let regular = draw.glyphs()[0].key.font_id;

    assert!(tree.node_mut(node).is_ok_and(|mut node| node.apply_property("font-style", &UiValue::Str("italic".into()))));
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let italic = draw.glyphs()[0].key.font_id;
    assert_ne!(regular, italic);
    assert!(cache.font(italic).unwrap().synthesis.skew().is_some());
}

#[test]
fn tabular_nums_reaches_opentype_shaping() {
    // Give the fixture's existing ffi substitution an opt-in tnum tag.
    let mut font = NOTOSERIF_AUTOHINT_SHAPING.to_vec();
    let tag = font.windows(4).position(|bytes| bytes == b"liga").unwrap();
    font[tag..tag + 4].copy_from_slice(b"tnum");
    let mut cache = font_cache(&font);
    let mut tree = UiTree::new();
    let key = (tree.id(), text_node(&mut tree, "ffi", 100.0));
    let mut style = TextStyle::default();
    let glyph_count = |cache: &mut TextLayoutCache, style: &TextStyle| {
        cache
            .shape_glyph_runs(
                key,
                "ffi",
                style.resolve(Direction::Ltr, None, 16.0),
                None,
                1.0,
            )
            .len()
    };
    assert_eq!(glyph_count(&mut cache, &style), 3);
    assert!(style.apply_property("font-variant-numeric", &UiValue::Str("tabular".into())));
    assert_eq!(glyph_count(&mut cache, &style), 1);
    assert!(style.apply_property("font-features", &UiValue::Str("tnum=0, ss01".into())));
    assert_eq!(glyph_count(&mut cache, &style), 3);
    assert!(style.apply_property("font-features", &UiValue::Str("tnum".into())));
    assert!(style.apply_property("font-variant-numeric", &UiValue::Str("normal".into())));
    assert_eq!(glyph_count(&mut cache, &style), 1);
    assert!(style.apply_property("font-features", &UiValue::Null));
    assert_eq!(glyph_count(&mut cache, &style), 3);
}

#[test]
fn authored_features_variation_axes_and_oblique_reach_shaping() {
    let mut tree = UiTree::new();
    let key = (tree.id(), text_node(&mut tree, "ffi", 100.0));
    let mut style = TextStyle::default();
    let mut cache = font_cache(NOTOSERIF_AUTOHINT_SHAPING);
    let count = |cache: &mut TextLayoutCache, style: &TextStyle| {
        cache
            .shape_glyph_runs(
                key,
                "ffi",
                style.resolve(Direction::Ltr, None, 16.0),
                None,
                1.0,
            )
            .len()
    };
    assert_eq!(count(&mut cache, &style), 1);
    assert!(style.apply_property("font-features", &UiValue::Str("ss01, liga=0".into())));
    assert_eq!(count(&mut cache, &style), 3);

    let mut cache = font_cache(font_test_data::AMSTELVAR_AVAR2_A);
    let get_font = |cache: &mut TextLayoutCache, style: &TextStyle| {
        cache.shape_glyph_runs(
            key,
            "A",
            style.resolve(Direction::Ltr, None, 16.0),
            None,
            1.0,
        )[0]
        .key
        .font_id
    };
    let regular = get_font(&mut cache, &style);
    assert!(style.apply_property("font-variations", &UiValue::Str("wght 850, wdth 90".into())));
    let heavier = get_font(&mut cache, &style);
    assert_ne!(regular, heavier);
    assert_ne!(
        cache.font(regular).unwrap().normalized_coords,
        cache.font(heavier).unwrap().normalized_coords,
    );
    assert!(style.apply_property("font-style", &UiValue::Str("oblique".into())));
    assert_eq!(style.font_style, fret_core::text::FontStyle::Oblique(None));
    assert!(style.apply_property("font-style", &UiValue::Str("oblique 12deg".into())));
    assert_eq!(
        style.font_style,
        fret_core::text::FontStyle::Oblique(Some(12.0))
    );
    let slanted = get_font(&mut cache, &style);
    assert_eq!(cache.font(slanted).unwrap().synthesis.skew(), Some(12.0));
}

#[test]
fn explicit_cap_trim_sizes_flex_labels_and_does_not_create_a_viewport_that_clips_the_ink() {
    use fret_core::{
        layout::{AlignItems, FlexDirection},
        semantics::{SemanticsNode, SemanticsRole},
    };
    use fret_render::Color;

    let mut tree = UiTree::new();
    let parent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(32.0);
            style.flex_direction = FlexDirection::Row;
            style.align_items = AlignItems::CENTER;
        }),
    );
    tree.node_mut(parent)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
        .unwrap();
    tree.spawn_child(
        parent,
        NodeKind::Box,
        NodeStyle::default().with(|style| style.width = Length::Px(8.0)),
    )
    .unwrap();
    let label = tree
        .spawn_child(
            parent,
            NodeKind::Text("Hgj".into()),
            NodeStyle::default().with(|style| style.text_color = Color::WHITE),
        )
        .unwrap();
    let mut node = tree.node_mut(label).unwrap();
    assert!(node.apply_property("line-height", &UiValue::I64(30)));
    assert!(node.apply_property("wrap", &UiValue::Bool(false)));
    let mut cache = font_cache(AHEM);
    solve(&mut tree, &mut cache);
    assert_eq!(tree.bounds(label).unwrap().height, 30.0);
    assert!(
        tree.node_mut(label)
            .unwrap()
            .apply_property("text-box-trim", &UiValue::Str("cap-alphabetic".into()))
    );
    solve(&mut tree, &mut cache);
    let bounds = tree.content_bounds(label).unwrap();
    assert!((bounds.height - 12.8).abs() <= 0.5, "{bounds:?}");
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        parent,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(matches!(draw.commands(), [DrawCmd::GlyphRun { .. }]));
    let cap_center = draw.glyphs()[0].y - 6.4;
    assert!((cap_center - 16.0).abs() <= 0.5, "{cap_center}");

    assert!(
        tree.node_mut(label)
            .unwrap()
            .apply_property("text-box-trim", &UiValue::Str("cap-baseline".into()))
    );
    solve(&mut tree, &mut cache);
    let baseline_height = tree.content_bounds(label).unwrap().height;
    assert!(baseline_height > bounds.height && baseline_height < 30.0);
}

#[test]
fn decorations_share_the_trimmed_origin_and_effect_passes_reuse_glyphs() {
    use fret_render::{Color, GlyphRunSource, Rect};

    let mut tree = UiTree::new();
    let mut cache = font_cache(AHEM);
    let label = text_node(&mut tree, "HH", 96.0);
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let green = Color::from_srgb8(0, 255, 0, 255);
    let mut node = tree.node_mut(label).unwrap();
    for (name, value) in [
        ("color", UiValue::Color(Color::WHITE)),
        ("text-box-trim", UiValue::Str("cap-alphabetic".into())),
        ("font-size", UiValue::I64(20)),
        ("line-height", UiValue::I64(32)),
        ("text-shadow-offset-x", UiValue::I64(3)),
        ("text-shadow-offset-y", UiValue::I64(-2)),
        ("text-shadow-color", UiValue::Color(red)),
        ("text-stroke-width", UiValue::I64(2)),
        ("text-stroke-color", UiValue::Color(blue)),
        (
            "text-decoration",
            UiValue::Str("underline line-through overline".into()),
        ),
        ("text-decoration-color", UiValue::Color(green)),
        ("text-decoration-thickness", UiValue::I64(2)),
        ("text-underline-offset", UiValue::I64(4)),
    ] {
        assert!(node.apply_property(name, &value), "{name}");
    }
    solve(&mut tree, &mut cache);
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        label,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let count = draw.glyphs().len();
    assert_eq!(count, 2);
    assert_eq!(draw.commands().len(), 6);
    for (command, (color, offset, stroke_width, tint_color_glyphs)) in draw.commands().iter().zip([
        (red, [3.0, -2.0], 0.0, true),
        (blue, [0.0; 2], 2.0, false),
        (Color::WHITE, [0.0; 2], 0.0, false),
    ]) {
        assert_eq!(
            *command,
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start: 0, count: 2 },
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            }
        );
    }
    let glyph = draw.glyphs()[0];
    for (command, y) in
        draw.commands()[3..]
            .iter()
            .zip([glyph.y + 4.0, glyph.y - 4.0, glyph.y - 16.0])
    {
        assert!(
            matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
            if *bounds == Rect::new(glyph.x, y, 40.0, 2.0) && *fill == green),
            "{command:?}"
        );
    }
}

#[test]
fn overlapping_rich_spans_keep_fill_and_decoration_properties_independent() {
    use fret_core::text::TextSpan;
    use fret_render::{Color, GlyphRunSource};

    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let mut tree = UiTree::new();
    let label = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: "ABCD".into(),
            spans: vec![
                TextSpan {
                    range: 0..3,
                    color: Some(blue),
                    ..Default::default()
                },
                TextSpan {
                    range: 1..4,
                    strikethrough: true,
                    ..Default::default()
                },
                TextSpan {
                    range: 2..3,
                    overline: true,
                    decoration_color: Some(red),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })),
        NodeStyle::default().with(|style| style.text_color = Color::WHITE),
    );
    let mut cache = font_cache(AHEM);
    solve(&mut tree, &mut cache);
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        label,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let mut fills = [Color::TRANSPARENT; 4];
    let mut strikes = Vec::new();
    let mut overline = Vec::new();
    for command in draw.commands() {
        match command {
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                color,
                ..
            } => {
                fills[*start as usize..(*start + *count) as usize].fill(*color);
            }
            DrawCmd::SdfQuad { bounds, fill, .. } if bounds.y <= 1.0 => {
                overline.push((bounds.x, *fill))
            }
            DrawCmd::SdfQuad { bounds, fill, .. } => strikes.push((bounds.x, *fill)),
            _ => {}
        }
    }
    assert_eq!(fills, [blue, blue, blue, Color::WHITE]);
    assert_eq!(strikes, [(16.0, blue), (32.0, red), (48.0, Color::WHITE)]);
    assert_eq!(overline, [(32.0, red)]);
}

#[test]
fn painting_a_rich_span_reuses_the_shape_but_changing_its_size_reshapes() {
    use fret_core::text::TextSpan;
    use fret_render::{Color, GlyphRunSource};

    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let mut rich = RichText {
        text: "AB".into(),
        spans: vec![TextSpan {
            range: 0..1,
            underline: true,
            link_id: Some("article".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let node = tree.spawn(
        NodeKind::RichText(Arc::new(rich.clone())),
        NodeStyle::default(),
    );
    let mut draw = DrawList::new();
    let mut paint = PaintCache::new();
    let render = |tree: &mut UiTree,
                  cache: &mut TextLayoutCache,
                  paint: &mut PaintCache,
                  draw: &mut DrawList| {
        solve(tree, cache);
        extract_draw_list(tree, node, cache, paint, 1.0, draw);
    };
    render(&mut tree, &mut cache, &mut paint, &mut draw);
    let original = draw.glyphs().to_vec();
    assert_eq!(original.len(), 2);
    let bounds = tree.bounds(node);
    cache.track_reshapes(8);

    let link = Color::from_srgb8(0, 120, 255, 255);
    let highlight = Color::from_srgb8(255, 210, 0, 255);
    let underline = Color::from_srgb8(200, 0, 100, 255);
    rich.spans[0].color = Some(link);
    rich.spans[0].background_color = Some(highlight);
    rich.spans[0].decoration_color = Some(underline);
    tree.node_mut(node)
        .unwrap()
        .set_kind(NodeKind::RichText(Arc::new(rich.clone())))
        .unwrap();
    render(&mut tree, &mut cache, &mut paint, &mut draw);
    assert_eq!(cache.drain_reshapes().0.count(), 0);
    assert_eq!(draw.glyphs(), original);
    assert_eq!(tree.bounds(node), bounds);
    let commands = draw.commands();
    let bg = commands.iter().position(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, fill, .. } if *fill == highlight && bounds.width == 16.0)).unwrap();
    let fg = commands.iter().position(|cmd| matches!(cmd, DrawCmd::GlyphRun { source: GlyphRunSource::Text { start: 0, count: 1 }, color, .. } if *color == link)).unwrap();
    let mark = commands.iter().position(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, fill, .. } if *fill == underline && bounds.width == 16.0)).unwrap();
    assert!(bg < fg && fg < mark);

    rich.spans[0].size = Some(28.0);
    tree.node_mut(node)
        .unwrap()
        .set_kind(NodeKind::RichText(Arc::new(rich)))
        .unwrap();
    render(&mut tree, &mut cache, &mut paint, &mut draw);
    assert_eq!(
        cache.drain_reshapes().0.collect::<Vec<_>>(),
        [(tree.id(), node)]
    );
    assert_eq!(draw.glyphs().len(), 2);
    assert_eq!(draw.glyphs()[0].key.size_px_q4, 28 * 16);
    assert_eq!(draw.glyphs()[1].key, original[1].key);
    assert_eq!(draw.glyphs()[1].x - draw.glyphs()[0].x, 28.0);
}

#[test]
fn variant_numeric_and_line_height_multipliers_use_native_property_dispatch() {
    use fret_core::text::LineHeight;
    let mut tree = UiTree::new();
    let id = text_node(&mut tree, "00", 96.0);
    for (value, expected) in [
        (UiValue::I64(20), LineHeight::Absolute(20.0)),
        (
            UiValue::Str("1.4x".into()),
            LineHeight::FontSizeRelative(1.4),
        ),
    ] {
        assert!(
            tree.node_mut(id)
                .unwrap()
                .apply_property("line-height", &value)
        );
        assert_eq!(tree.text_style(id).unwrap().line_height, expected);
    }
    for invalid in ["NaNx", "-2x", "infx", "1.4"] {
        assert!(
            !tree
                .node_mut(id)
                .unwrap()
                .apply_property("line-height", &UiValue::Str(invalid.into()))
        );
        assert_eq!(
            tree.text_style(id).unwrap().line_height,
            LineHeight::FontSizeRelative(1.4)
        );
    }
    for (value, tabular) in [("tabular", true), ("normal", false)] {
        assert!(
            tree.node_mut(id)
                .unwrap()
                .apply_property("font-variant-numeric", &UiValue::Str(value.into()))
        );
        assert_eq!(tree.text_style(id).unwrap().tabular_nums, tabular);
    }
    assert!(
        tree.node_mut(id)
            .unwrap()
            .apply_property("line-height", &UiValue::Null)
    );
    assert_eq!(tree.text_style(id).unwrap().line_height, LineHeight::NORMAL);
}

#[test]
fn fractional_glyph_advances_survive_vertical_metric_quantization() {
    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let id = text_node(&mut tree, "AAA", 120.0);
    let size = 16.25;
    let scale = 1.5;
    let style = TextStyle::default().with(|s| s.font_size = Length::Px(size));
    let glyphs = cache.shape_glyph_runs(
        (tree.id(), id),
        "AAA",
        style.resolve(Direction::Ltr, None, 16.0),
        None,
        scale,
    );
    let advance = (glyphs[1].x - glyphs[0].x) * scale;
    assert_eq!(advance, size * scale);
    assert_ne!(advance.fract(), 0.0);
    assert_eq!((glyphs[0].y * scale).fract(), 0.0);
}

#[test]
fn nowrap_ellipsis_uses_the_width_and_preserves_cached_glyphs_across_probes() {
    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let key = (tree.id(), text_node(&mut tree, "ABCDE", 52.0));
    let mut style = TextStyle::default().with(|style| style.wrap = false);
    assert!(style.apply_property("text-overflow", &UiValue::Str("ellipsis".into())));
    let style = style.resolve(Direction::Ltr, None, 16.0);
    let expected = cache
        .shape_glyph_runs(key, "AB…", style, None, 1.0)
        .to_vec();
    assert_eq!(expected.len(), 3);
    assert_eq!(
        cache.shape_glyph_runs(key, "ABCDE", style, Some(52.0), 1.0),
        expected
    );
    assert!(cache.glyphs(key, "ABCDE", style, Some(80.0), 1.0).is_none());
    assert_eq!(
        cache
            .measure_intrinsic(key, "ABCDE", style, AvailableSpace::MaxContent, 1.0)
            .0,
        80.0
    );
    assert_eq!(
        cache.glyphs(key, "ABCDE", style, Some(52.0), 1.0),
        Some(expected.as_slice())
    );
    assert_eq!(
        cache
            .shape_glyph_runs(key, "ABCDE", style, Some(80.0), 1.0)
            .len(),
        5
    );
    assert!(
        cache
            .shape_glyph_runs(key, "ABCDE", style, Some(4.0), 1.0)
            .is_empty()
    );
}

#[test]
fn max_lines_limits_height_and_paint_while_semantics_keep_all_lines() {
    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let node = text_node(&mut tree, "AA AA AA AA", 52.0);
    let mut draw = DrawList::new();
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("line-height", &UiValue::I64(20)))
    );
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("max-lines", &UiValue::I64(2)))
    );
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(tree.bounds(node).unwrap().height, 40.0);
    let glyphs = draw.glyphs().to_vec();

    assert!(tree.node_mut(node).is_ok_and(|mut node| {
        node.apply_property("text-overflow", &UiValue::Str("ellipsis".into()))
    }));
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(tree.bounds(node).unwrap().height, 40.0);
    let plain = TextStyle::default();
    let marker = cache.shape_glyph_runs(
        (tree.id(), node),
        "…",
        plain.resolve(Direction::Ltr, None, 16.0),
        None,
        1.0,
    )[0];
    assert_ne!(glyphs.last().unwrap().key, marker.key);
    assert_eq!(draw.glyphs().last().unwrap().key, marker.key);
    assert_eq!(draw.glyphs().last().unwrap().y - draw.glyphs()[0].y, 20.0);
    let lines: Vec<_> = cache.semantic_lines(&tree, node).collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines.last().unwrap().0.end, "AA AA AA AA".len());

    tree.set_text_selectable(node, true);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs().len(), "AA AA AA AA".len());
    assert!(
        draw.commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::PushClip(_)))
    );
    tree.set_text_selectable(node, false);

    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("max-lines", &UiValue::Null))
    );
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(tree.bounds(node).unwrap().height, 80.0);
    assert!(draw.glyphs().iter().all(|glyph| glyph.key != marker.key));

    tree.node_mut(node)
        .and_then(|mut node| node.set_kind(NodeKind::Text("AA\n".into())))
        .unwrap();
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("max-lines", &UiValue::I64(1)))
    );
    solve(&mut tree, &mut cache);
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(tree.bounds(node).unwrap().height, 20.0);
    assert!(draw.glyphs().iter().all(|glyph| glyph.key != marker.key));
}

#[test]
fn bidi_ellipsis_cuts_the_visual_end_of_a_mixed_line() {
    let mut cache = font_cache(AHEM);
    assert_eq!(
        cache.register_font_bytes(NOTOSERIFHEBREW_AUTOHINT_METRICS),
        1
    );
    let mut tree = UiTree::new();
    let key = (tree.id(), text_node(&mut tree, "א 123456", 64.0));
    let mut style = TextStyle::default().with(|style| style.wrap = false);
    assert!(style.apply_property("text-overflow", &UiValue::Str("ellipsis".into())));
    let style = style.resolve(Direction::Ltr, None, 16.0);
    let marker = cache.shape_glyph_runs(key, "…", style, None, 1.0)[0].key;
    let full = cache
        .shape_glyph_runs(key, "א 123456", style, None, 1.0)
        .to_vec();
    let short = cache.shape_glyph_runs(key, "א 123456", style, Some(64.0), 1.0);
    assert_eq!(short[0].key, marker);
    assert!(short.len() > 3 && short.len() < full.len());
    assert!(
        short[1..]
            .iter()
            .map(|glyph| glyph.key)
            .eq(full[full.len() - short.len() + 1..]
                .iter()
                .map(|glyph| glyph.key))
    );
    assert!(short[0].x >= 0.0 && short[0].x < short[1].x);
}

#[test]
fn ellipsis_keeps_or_drops_a_whole_shaped_ligature() {
    let mut cache = font_cache(NOTOSERIF_AUTOHINT_SHAPING);
    assert_eq!(cache.register_font_bytes(AHEM), 1);
    let mut tree = UiTree::new();
    let key = (tree.id(), text_node(&mut tree, "ffiHH", 30.0));
    let mut style = TextStyle::default().with(|style| style.wrap = false);
    assert!(style.apply_property("text-overflow", &UiValue::Str("ellipsis".into())));
    let style = style.resolve(Direction::Ltr, None, 16.0);
    let ligature = cache.shape_glyph_runs(key, "ffi", style, None, 1.0);
    assert_eq!(ligature.len(), 1);
    let ligature = ligature[0].key;
    let marker = cache.shape_glyph_runs(key, "…", style, None, 1.0)[0].key;
    let short = cache.shape_glyph_runs(key, "ffiHH", style, Some(28.0), 1.0);
    assert!(short.iter().map(|glyph| glyph.key).eq([marker]));
    let wide = cache.shape_glyph_runs(key, "ffiHH", style, Some(34.0), 1.0);
    assert!(wide.iter().map(|glyph| glyph.key).eq([ligature, marker]));
}

#[test]
fn ellipsis_preserves_the_position_of_visible_inline_boxes() {
    let mut tree = UiTree::new();
    let value = "A\u{fffc}BCD";
    let node = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: value.into(),
            spans: Vec::new(),
            inline_boxes: vec![InlineBox {
                id: 42,
                index: 1,
                width: 10.0,
                height: 10.0,
                baseline: None,
                vertical_align: VerticalAlign::default(),
            }],
        })),
        NodeStyle::default().with(|style| style.width = Length::Px(42.0)),
    );
    let mut cache = font_cache(AHEM);
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("wrap", &UiValue::Bool(false)))
    );
    assert!(tree.node_mut(node).is_ok_and(|mut node| {
        node.apply_property("text-overflow", &UiValue::Str("ellipsis".into()))
    }));
    solve(&mut tree, &mut cache);
    let boxes: Vec<_> = cache.inline_boxes(&tree, node).collect();
    let [(id, bounds)] = boxes.as_slice() else {
        panic!("expected one inline box")
    };
    assert_eq!((*id, bounds.x, bounds.width), (42, 16.0, 10.0));
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs().len(), 2);
    assert_eq!(draw.glyphs()[1].x, bounds.x + bounds.width);

    tree.node_mut(node)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(41.0)))
        .unwrap();
    solve(&mut tree, &mut cache);
    assert!(cache.inline_boxes(&tree, node).next().is_none());
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs().len(), 2);
    assert_eq!(draw.glyphs()[1].x, 16.0);
    assert_eq!(
        cache.semantic_lines(&tree, node).next().unwrap().0,
        0..value.len()
    );
}

#[test]
fn multiline_editor_still_paints_and_positions_the_caret_in_full_text() {
    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let value = "AA AA AA";
    let node = text_node(&mut tree, value, 52.0);
    tree.node_mut(node)
        .and_then(|mut node| node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All))
        .unwrap();
    tree.set_text_input(
        node,
        Some(TextEditConfig::default().with(|config| config.multiline = true)),
    );
    assert!(tree.node_mut(node).is_ok_and(|mut node| {
        node.apply_property("text-overflow", &UiValue::Str("ellipsis".into()))
    }));
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("max-lines", &UiValue::I64(1)))
    );
    assert!(tree.set_focus_in(node, node));
    solve(&mut tree, &mut cache);
    let bounds = tree.bounds(node).unwrap();
    let caret = tree.ime_query(node, &mut cache).unwrap().cursor_area;
    assert!(caret.y >= bounds.y && caret.y + caret.height <= bounds.y + bounds.height);
    assert_eq!(tree.text_edit(node).unwrap().draft(), value);
    assert_eq!(cache.semantic_lines(&tree, node).count(), 3);

    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        node,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert_eq!(draw.glyphs().len(), value.len());
}

#[test]
fn clip_reveal_keeps_wrapped_glyph_positions_and_clips_the_revealed_axis() {
    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let node = text_node(&mut tree, "AAAA AAAA AAAA", 160.0);
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    solve(&mut tree, &mut cache);
    extract_draw_list(&tree, node, &mut cache, &mut paint, 1.0, &mut draw);
    let positions = |draw: &DrawList| {
        draw.glyphs()
            .iter()
            .map(|glyph| [glyph.x, glyph.y])
            .collect::<Vec<_>>()
    };
    let expanded = positions(&draw);
    assert!(expanded.iter().any(|[x, _]| *x >= 80.0));
    assert!(expanded.iter().any(|[_, y]| *y > expanded[0][1]));

    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("reveal-width", &UiValue::F64(0.5))
    );
    solve(&mut tree, &mut cache);
    extract_draw_list(&tree, node, &mut cache, &mut paint, 1.0, &mut draw);
    assert_eq!(tree.bounds(node).unwrap().width, 80.0);
    assert_eq!(positions(&draw), expanded);
    assert!(
        matches!(draw.commands().first(), Some(DrawCmd::PushClip(fret_render::ClipShape::Box(clip)))
        if clip.resolve(None).contains([79.0, 100.0]) && !clip.resolve(None).contains([81.0, 10.0]))
    );
}

#[test]
fn single_line_display_text_self_clips_with_or_without_ellipsis() {
    use fret_core::text::TextOverflow;
    use fret_render::{BorderWidths, ClipShape};

    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Text("ABCDEF".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(54.0);
            style.height = Length::Px(26.0);
            style.border_width = 2.0;
        }),
    );
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    for (overflow, glyph_count) in [(TextOverflow::Clip, 6), (TextOverflow::Ellipsis, 3)] {
        tree.node_mut(node)
            .unwrap()
            .set_text_style(Some(TextStyle::default().with(|style| {
                style.wrap = false;
                style.text_overflow = overflow;
            })))
            .unwrap();
        solve(&mut tree, &mut cache);
        extract_draw_list(&tree, node, &mut cache, &mut paint, 1.0, &mut draw);
        let expected = ClipShape::padding_box(
            tree.bounds(node).unwrap(),
            Default::default(),
            BorderWidths::all(2.0),
            [true; 2],
        );
        assert_eq!(draw.glyphs().len(), glyph_count);
        assert!(matches!(
            draw.commands(),
            [DrawCmd::PushClip(clip), DrawCmd::GlyphRun { .. }, DrawCmd::PopClip] if *clip == expected
        ));
    }

    // Non-overflowing single-line display labels stay on the zero-clip fast path.
    let short = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(54.0);
            style.height = Length::Px(26.0);
        }),
    );
    tree.node_mut(short)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.wrap = false;
        })))
        .unwrap();
    solve(&mut tree, &mut cache);
    extract_draw_list(&tree, short, &mut cache, &mut paint, 1.0, &mut draw);
    assert!(matches!(draw.commands(), [DrawCmd::GlyphRun { .. }]));
}

#[test]
fn selectable_multiline_prose_keeps_visible_overflow_even_with_a_selection() {
    use fret_core::layout::EdgeInsets;

    let mut cache = font_cache(AHEM);
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Text("AA\nAA\nAA".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(54.0);
            style.height = Length::Px(26.0);
            style.padding = EdgeInsets::all(Length::Px(4.0));
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_selectable(node, true);
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    for focused in [false, true] {
        if focused {
            assert!(tree.set_focus_in(node, node));
            assert!(tree.set_text_selection_utf16(node, [0, 2]));
        }
        solve(&mut tree, &mut cache);
        extract_draw_list(&tree, node, &mut cache, &mut paint, 1.0, &mut draw);
        assert_eq!(draw.glyphs().len(), 6);
        assert!(draw.glyphs().last().unwrap().y > tree.bounds(node).unwrap().height);
        assert!(
            !draw
                .commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::PushClip(_)))
        );
        assert_eq!(
            draw.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. })),
            focused
        );
    }
}

#[test]
fn plain_and_rich_leaf_glyphs_respect_axis_overflow() {
    use fret_core::layout::Overflow;
    let mut cache = font_cache(AHEM);
    for kind in [
        NodeKind::Text("ABCDEF".into()),
        NodeKind::RichText(Arc::new(RichText {
            text: "ABCDEF".into(),
            ..Default::default()
        })),
    ] {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            kind,
            NodeStyle::default().with(|s| {
                s.width = Length::Px(24.0);
                s.height = Length::Px(16.0);
                s.overflow_x = Overflow::Clip;
            }),
        );
        assert!(
            tree.node_mut(node)
                .is_ok_and(|mut node| node.apply_property("wrap", &UiValue::Bool(false)))
        );
        solve(&mut tree, &mut cache);
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            node,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert_eq!(draw.glyphs().len(), 6);
        assert!(
            matches!(draw.commands(), [DrawCmd::PushClip(fret_render::ClipShape::Box(clip)), DrawCmd::GlyphRun { .. }, DrawCmd::PopClip] if !clip.resolve(None).contains([24.1, 8.0]) && clip.resolve(None).contains([23.9, 25.0]) && !clip.bounds.contains(23.9, 25.0))
        );
    }
}

#[test]
fn long_text_in_a_54px_leaf_clips_to_its_own_padding_box() {
    use fret_core::layout::Overflow;
    use fret_render::{BorderWidths, ClipShape};

    let mut cache = font_cache(AHEM);
    for (horizontal, vertical, clip_children) in [
        (Overflow::Clip, Overflow::Visible, false),
        (Overflow::Hidden, Overflow::Visible, false),
        (Overflow::Scroll, Overflow::Visible, false),
        (Overflow::Visible, Overflow::Hidden, false),
        (Overflow::Visible, Overflow::Visible, true),
    ] {
        let mut tree = UiTree::new();
        let field = tree.spawn(
            NodeKind::Text("ABCDEFGHIJKLMNOPQRSTUVWXYZ".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(54.0);
                style.height = Length::Px(26.0);
                style.border_width = 2.0;
                style.overflow_x = horizontal;
                style.overflow_y = vertical;
                style.clip_children = clip_children;
            }),
        );
        assert!(
            tree.node_mut(field)
                .unwrap()
                .apply_property("wrap", &false.into())
        );
        solve(&mut tree, &mut cache);
        let bounds = tree.bounds(field).unwrap();
        assert_eq!(bounds.width, 54.0);
        let axes =
            [horizontal, vertical].map(|overflow| clip_children || overflow != Overflow::Visible);
        let expected =
            ClipShape::padding_box(bounds, Default::default(), BorderWidths::all(2.0), axes);
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            field,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert_eq!(draw.glyphs().len(), 26);
        assert!(matches!(
            draw.commands(),
            [DrawCmd::PushClip(clip), DrawCmd::GlyphRun { .. }, DrawCmd::PopClip] if *clip == expected
        ));
    }
}
