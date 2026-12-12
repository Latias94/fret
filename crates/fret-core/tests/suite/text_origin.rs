use fret_core::{
    ChangeSource, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, UiTree,
    UiValue, Utf16Range,
    layout::{
        AlignItems, AlignSelf, EdgeInsets, FlexDirection, LayoutPass, Length, ViewportMetrics,
    },
    paint::{PaintCache, extract_draw_list},
    semantics::{SemanticsNode, SemanticsRole},
    text::{TextLayoutCache, TextVerticalAlign},
};
use fret_render::{DrawCmd, DrawList, Rect, UiSurface};

#[track_caller]
fn near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 0.001, "{actual} vs {expected}");
}

fn paint(tree: &UiTree, root: NodeId, cache: &mut TextLayoutCache, scale: f32) -> DrawList {
    let mut draw = DrawList::new();
    extract_draw_list(tree, root, cache, &mut PaintCache::new(), scale, &mut draw);
    draw
}

#[test]
fn overflowing_vertically_aligned_line_keeps_its_center() {
    let mut tree = UiTree::new();
    let label = tree.spawn(
        NodeKind::Text("H".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(48.0);
            style.height = Length::Px(32.0);
        }),
    );
    assert!(
        tree.node_mut(label)
            .unwrap()
            .apply_property("line-height", &UiValue::I64(38))
    );
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    let frame = |tree: &mut UiTree, cache: &mut TextLayoutCache| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])).with_text(cache, 1.0));
        paint(tree, label, cache, 1.0).glyphs()[0].y
    };
    let top = frame(&mut tree, &mut cache);
    assert!(tree.set_text_vertical_align(label, Some(TextVerticalAlign::Bottom)));
    near(frame(&mut tree, &mut cache), top);
    assert!(tree.set_text_vertical_align(label, Some(TextVerticalAlign::Center)));
    near(frame(&mut tree, &mut cache), top - 3.0);
}

#[test]
fn single_line_controls_center_the_font_caps_in_32_and_36_pixel_boxes() {
    let cap_ratio = 1462.0 / 2048.0;
    for height in [32.0, 36.0] {
        for (editor, line_height) in [
            (false, "normal"),
            (true, "normal"),
            (false, "48px"),
            (true, "48px"),
        ] {
            let mut tree = UiTree::new();
            let control = tree.spawn(
                NodeKind::Text("H".into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(90.0);
                    style.height = Length::Px(height);
                    style.padding = EdgeInsets::all(Length::Px(4.0));
                    style.focus_mode = fret_core::FocusMode::All;
                }),
            );
            if editor {
                tree.set_text_input(control, Some(Default::default()));
                assert!(tree.set_focus_in(control, control));
            } else {
                tree.node_mut(control)
                    .unwrap()
                    .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
                    .unwrap();
            }
            let mut node = tree.node_mut(control).unwrap();
            assert!(node.apply_property("font-size", &UiValue::I64(20)));
            if line_height == "48px" {
                assert!(node.apply_property("line-height", &UiValue::I64(48)));
            }
            let mut cache = TextLayoutCache::new();
            assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([100.0, 60.0])).with_text(&mut cache, 1.0),
            );
            let draw = paint(&tree, control, &mut cache, 1.0);
            let glyph = draw.glyphs()[0];
            near(
                cache.font(glyph.key.font_id).unwrap().cap_height_ratio,
                cap_ratio,
            );
            let bounds = tree.content_bounds(control).unwrap();
            let center = bounds.y + bounds.height * 0.5;
            let cap_center = glyph.y - 20.0 * cap_ratio * 0.5;
            assert!(
                (cap_center - center).abs() <= 0.5,
                "height {height}, line-height {line_height}, editor {editor}: {cap_center} vs {center}"
            );
        }
    }
}

#[test]
fn mapped_paint_uses_layout_raster_scale_when_given_raw_dpi() {
    use fret_core::{UiScalePolicy, UiScaleSnap, layout::Direction, text::TextStyle};

    for policy in [
        UiScalePolicy::ContainAspect {
            reference: [320.0, 180.0],
        },
        UiScalePolicy::MatchReference {
            reference: [320.0, 180.0],
            match_height: 0.0,
        },
    ] {
        let dpi = 1.5;
        let mapping = policy.resolve(
            [800.0, 600.0],
            dpi,
            1.0,
            UiScaleSnap::Continuous,
            Default::default(),
        );
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Text("mapped".into()), NodeStyle::default());
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        tree.layout(
            LayoutPass::new(mapping.into())
                .with_mapping(mapping)
                .with_text(&mut cache, dpi),
        );

        let draw = paint(&tree, root, &mut cache, dpi);
        let style = TextStyle::default();
        let style = style.resolve(Direction::Ltr, None, 16.0);
        let width = tree.content_bounds(root).unwrap().width;
        let cached = cache.glyphs(
            (tree.id(), root),
            "mapped",
            style,
            Some(width),
            mapping.scale(),
        );
        assert!(!draw.glyphs().is_empty());
        assert!(
            cached.is_some(),
            "paint must retain the layout's raster scale"
        );
        let mapped = paint(&tree, root, &mut cache, mapping.scale());
        assert_eq!(draw.glyphs(), mapped.glyphs());
    }
}

#[test]
fn glyph_selection_pointer_and_ime_use_the_same_physical_origin() {
    // The final case separates presentation density from glyph raster density.
    for (density, raster) in [(1.0, 1.0), (1.5, 1.5), (2.0, 2.0), (1.5, 2.0)] {
        let mut tree = UiTree::new();
        let field = tree.spawn(
            NodeKind::Text("ABC".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(90.0);
                style.height = Length::Px(53.4);
                style.inset.start = Length::Px(2.4);
                style.inset.top = Length::Px(3.3);
                style.padding = EdgeInsets::all(Length::Px(1.2));
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        assert!(
            tree.node_mut(field)
                .unwrap()
                .apply_property("text-box-trim", &UiValue::Str("cap-alphabetic".into()),)
        );
        tree.set_text_input(field, Some(Default::default()));
        assert!(tree.set_focus_in(field, field));
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([160.0, 90.0]))
                .with_text(&mut cache, raster)
                .for_surface(UiSurface::ScreenOverlay {
                    width: 160.0,
                    height: 90.0,
                    scale_factor: density,
                }),
        );
        let content = tree.content_bounds(field).unwrap();
        let snap = |v: f32| (v * density).round() / density;
        let x = snap(content.x);
        let relative_baseline = cache.shape_glyph_runs(
            (tree.id(), field),
            "ABC",
            fret_core::text::TextStyle::default().resolve(
                fret_core::layout::Direction::Ltr,
                None,
                16.0,
            ),
            None,
            raster,
        )[0]
        .y;
        assert!(tree.set_text_selection_utf16(field, [0, 0]));
        let draw = paint(&tree, field, &mut cache, raster);
        near(draw.glyphs()[0].x, x);
        let baseline = draw.glyphs()[0].y;
        let y = baseline - relative_baseline;
        let optical_center = baseline - 12.8 / 2.0;
        let content_center = content.y + content.height / 2.0;
        assert!(
            (optical_center - content_center).abs() <= 0.5,
            "{optical_center} vs {content_center}"
        );
        let caret = tree.ime_query(field, &mut cache).unwrap().cursor_area;
        near(caret.x, x);
        near(caret.y, y);
        assert!(
            draw.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, .. } if *bounds == caret))
        );

        let point = [x + 17.0, y + 8.0];
        assert_eq!(
            tree.char_index_for_point_utf16(field, point, &mut cache),
            Some(1)
        );
        for pressed in [true, false] {
            let event = if pressed {
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                }
            } else {
                InputEvent::PointerUp {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                }
            };
            let _ = tree.dispatch(field, event, Default::default());
        }
        assert_eq!(
            tree.selected_range_utf16(field),
            Some(Utf16Range::new(1, 1))
        );
        assert!(tree.set_text_selection_utf16(field, [1, 2]));
        let range = tree
            .bounds_for_range_utf16(field, Utf16Range::new(1, 2), &mut cache)
            .unwrap();
        near(range.x, x + 16.0);
        near(range.y, y);
        let draw = paint(&tree, field, &mut cache, raster);
        assert!(draw.commands().iter().any(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, fill, .. } if *bounds == range && fill.a == 0.25)));
        let _ = tree.dispatch(
            field,
            InputEvent::ImePreedit {
                text: "Z".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        let query = tree.ime_query(field, &mut cache).unwrap();
        assert_eq!(query.marked_range_utf16, Some(Utf16Range::new(1, 2)));
        assert_eq!(query.cursor_area, range);
    }
}

#[test]
fn mixed_font_row_aligns_the_first_painted_baseline_including_padding_and_centering() {
    use fret_core::behaviors::{Layer, LayerKind, Placement};

    let mut tree = UiTree::new();
    let row = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.flex_direction = FlexDirection::Row;
            s.align_items = AlignItems::START;
        }),
    );
    let child = |tree: &mut UiTree, value: &str, height, top| {
        tree.spawn_child(
            row,
            NodeKind::Text(value.into()),
            NodeStyle::default().with(|s| {
                s.align_self = Some(AlignSelf::BASELINE);
                s.width = Length::Px(100.0);
                s.height = Length::Px(height);
                s.padding.top = Length::Px(top);
            }),
        )
        .unwrap()
    };
    let label = child(&mut tree, "A\nA", 60.0, 4.3);
    let field = child(&mut tree, "1", 48.0, 2.7);
    let button = child(&mut tree, "B", 76.0, 7.4);
    tree.set_text_input(field, Some(Default::default()));
    tree.node_mut(button)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
        .unwrap();
    let popover = tree
        .spawn_child(button, NodeKind::Box, NodeStyle::default())
        .unwrap();
    assert_eq!(tree.text_vertical_align(button), TextVerticalAlign::Top);
    tree.park_layer(popover).unwrap();
    assert_eq!(tree.text_vertical_align(button), TextVerticalAlign::Center);
    tree.open_layer(
        row,
        Layer::new(popover, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(button);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    for (id, font, size) in [
        (label, "Noto Sans", 25),
        (field, "Ahem", 16),
        (button, "Ahem", 21),
    ] {
        let mut node = tree.node_mut(id).unwrap();
        assert!(node.apply_property("font-family", &UiValue::Str(font.into())));
        let _ = node.apply_property("font-size", &UiValue::I64(size));
    }
    assert_eq!(tree.text_vertical_align(label), TextVerticalAlign::Top);
    assert_eq!(tree.text_vertical_align(field), TextVerticalAlign::Center);
    assert_eq!(tree.text_vertical_align(button), TextVerticalAlign::Center);
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    cache.register_font_bytes(ttf_noto_sans::REGULAR);
    for scale in [1.0, 1.5, 2.0] {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([400.0, 140.0])).with_text(&mut cache, scale),
        );
        let label = paint(&tree, label, &mut cache, scale);
        let numeric = paint(&tree, field, &mut cache, scale);
        let action = paint(&tree, button, &mut cache, scale);
        assert_ne!(
            label.glyphs()[0].key.font_id,
            numeric.glyphs()[0].key.font_id
        );
        assert!(label.glyphs().last().unwrap().y > label.glyphs()[0].y);
        near(numeric.glyphs()[0].y, label.glyphs()[0].y);
        near(action.glyphs()[0].y, label.glyphs()[0].y);
    }
}

#[test]
fn multiline_placeholder_positions_its_own_block() {
    use fret_core::text::TextEditConfig;

    let mut tree = UiTree::new();
    let field = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle::default().with(|s| {
            s.width = Length::Px(100.0);
            s.height = Length::Px(80.0);
        }),
    );
    tree.set_text_input(
        field,
        Some(TextEditConfig::default().with(|config| config.multiline = true)),
    );
    assert!(tree.set_text_placeholder(field, Some("A\nB".into())));
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    let frame = |tree: &mut UiTree, cache: &mut TextLayoutCache| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 100.0])).with_text(cache, 1.0));
        let draw = paint(tree, field, cache, 1.0);
        let [a, b] = draw.glyphs() else {
            panic!("expected a two-line hint");
        };
        near(b.y - a.y, 16.0);
        a.y
    };
    let top = frame(&mut tree, &mut cache);
    for (align, offset) in [
        (TextVerticalAlign::Center, 24.0),
        (TextVerticalAlign::Bottom, 48.0),
    ] {
        assert!(tree.set_text_vertical_align(field, Some(align)));
        near(frame(&mut tree, &mut cache), top + offset);
    }
}

#[test]
fn semantic_role_and_explicit_alignment_refresh_a_warm_baseline() {
    use fret_core::DirtyFlags;
    let mut tree = UiTree::new();
    let id = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.height = Length::Px(48.0);
            style.width = Length::Px(100.0);
        }),
    );
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    let frame = |tree: &mut UiTree, cache: &mut TextLayoutCache| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 80.0])).with_text(cache, 1.0));
        let baseline = paint(tree, id, cache, 1.0).glyphs()[0].y;
        tree.clear_dirty();
        baseline
    };
    let top = frame(&mut tree, &mut cache);
    tree.node_mut(id)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
        .unwrap();
    assert!(
        tree.dirty_flags(id)
            .contains(DirtyFlags::PAINT | DirtyFlags::LAYOUT)
    );
    near(frame(&mut tree, &mut cache), top + 17.0);
    assert!(
        tree.node_mut(id)
            .unwrap()
            .apply_property("vertical-align", &UiValue::Str("top".into()))
    );
    near(frame(&mut tree, &mut cache), top);
    tree.node_mut(id)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::new(SemanticsRole::Button).with(|s| s.label = Some("Label".into())),
        ))
        .unwrap();
    assert_eq!(tree.dirty_flags(id), DirtyFlags::A11Y);
    assert!(
        tree.node_mut(id)
            .unwrap()
            .apply_property("vertical-align", &UiValue::Null)
    );
    near(frame(&mut tree, &mut cache), top + 17.0);
}

#[test]
fn querying_two_roots_in_reverse_uses_each_roots_raster_metrics_and_origin() {
    use fret_core::layout::RootSizing;
    let mut tree = UiTree::new();
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    let mut fields = Vec::new();
    for scale in [2.0, 1.0] {
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let field = tree
            .spawn_child(
                root,
                NodeKind::Text("A".into()),
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(72.0);
                    s.height = Length::Px(50.7);
                    s.padding.top = Length::Px(1.7);
                }),
            )
            .unwrap();
        tree.set_text_input(field, Some(Default::default()));
        assert!(
            tree.node_mut(field)
                .unwrap()
                .apply_property("font-size", &UiValue::F64(15.7))
        );
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([140.0, 80.0]))
                .for_root(root, RootSizing::Surface)
                .with_text(&mut cache, scale),
        );
        let rect = tree
            .bounds_for_range_utf16(field, Utf16Range::new(0, 1), &mut cache)
            .unwrap();
        fields.push((field, rect));
    }
    assert_ne!(fields[0].1, fields[1].1);
    for (field, expected) in fields.into_iter().rev() {
        assert_eq!(
            tree.bounds_for_range_utf16(field, Utf16Range::new(0, 1), &mut cache),
            Some(expected)
        );
    }
}

#[test]
fn active_preedit_tracks_ancestor_scroll_without_repainting_or_layout() {
    use fret_core::layout::Overflow;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.flex_direction = FlexDirection::Column;
            s.overflow_y = Overflow::Scroll;
            s.width = Length::Px(120.0);
            s.height = Length::Px(50.0);
        }),
    );
    let child = |tree: &mut UiTree, kind, height| {
        tree.spawn_child(
            root,
            kind,
            NodeStyle::default().with(|s| {
                s.focus_mode = fret_core::FocusMode::All;
                s.flex_shrink = 0.0;
                s.height = Length::Px(height);
            }),
        )
        .unwrap()
    };
    child(&mut tree, NodeKind::Box, 8.0);
    let field = child(&mut tree, NodeKind::Text("A".into()), 32.0);
    child(&mut tree, NodeKind::Box, 64.0);
    tree.set_text_input(field, Some(Default::default()));
    assert!(tree.set_focus_in(root, field));
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 80.0])).with_text(&mut cache, 1.5));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "Z".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let before = tree.ime_query(root, &mut cache).unwrap();
    assert_eq!(before.marked_range_utf16, Some(Utf16Range::new(1, 2)));
    assert!(tree.set_scroll_offset(root, [0.0, 6.5]));
    let after = tree.ime_query(root, &mut cache).unwrap();
    assert!((before.cursor_area.y - after.cursor_area.y - 6.5).abs() <= 1.0 / 1.5);
    assert_eq!(before.marked_range_utf16, after.marked_range_utf16);
    assert_eq!(
        tree.bounds_for_range_utf16(field, Utf16Range::new(1, 2), &mut cache),
        Some(after.cursor_area)
    );
}

#[test]
fn placeholder_is_muted_paint_and_never_becomes_draft_or_ime_text() {
    let mut tree = UiTree::new();
    let id = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle::default().with(|s| {
            s.height = Length::Px(44.0);
            s.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(id, Some(Default::default()));
    assert!(
        tree.node_mut(id)
            .unwrap()
            .apply_property("placeholder", &UiValue::Str("Search".into()))
    );
    assert!(tree.set_focus_in(id, id));
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut cache, 1.0));
    assert_eq!(tree.bounds(id).unwrap().width, 6.0 * 16.0);
    let draw = paint(&tree, id, &mut cache, 1.0);
    assert_eq!(draw.glyphs().len(), 6);
    assert!(draw.commands().iter().any(
        |cmd| matches!(cmd, DrawCmd::GlyphRun { color, .. } if color.a > 0.0 && color.a < 1.0)
    ));
    assert_eq!(
        tree.semantic_node(id).unwrap().placeholder.as_deref(),
        Some("Search")
    );
    assert!(
        cache
            .semantic_runs(&tree, id)
            .unwrap()
            .iter()
            .all(|run| run.bytes.is_empty())
    );
    assert_eq!(
        tree.char_index_for_point_utf16(id, [90.0, 22.0], &mut cache),
        Some(0)
    );
    assert_eq!(tree.text_for_range_utf16(id, Utf16Range::new(0, 1)), None);
    let empty_ime = tree.ime_query(id, &mut cache).unwrap().cursor_area;
    assert_eq!(empty_ime, Rect::new(0.0, 15.0, 1.0, 16.0));

    let _ = tree.dispatch(
        id,
        InputEvent::ImePreedit {
            text: "A".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert_eq!(paint(&tree, id, &mut cache, 1.0).glyphs().len(), 1);
    assert_eq!(tree.marked_range_utf16(id), Some(Utf16Range::new(0, 1)));
    let _ = tree.dispatch(
        id,
        InputEvent::ImePreedit {
            text: "".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert_eq!(paint(&tree, id, &mut cache, 1.0).glyphs().len(), 6);
    assert!(tree.paste_text(id, "Go", ChangeSource::Keyboard));
    assert_eq!(paint(&tree, id, &mut cache, 1.0).glyphs().len(), 2);
    assert_eq!(tree.text_edit(id).unwrap().draft(), "Go");
}

#[test]
fn auto_height_single_line_input_preserves_descenders_below_cap_trimmed_box() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::Text("gyp".into()), NodeStyle::default());
    tree.set_text_input(id, Some(Default::default()));
    assert!(
        tree.node_mut(id)
            .unwrap()
            .apply_property("font-size", &UiValue::I64(20))
    );
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut cache, 1.0));
    let bounds = tree.bounds(id).unwrap();
    let draw = paint(&tree, id, &mut cache, 1.0);
    let clip = draw
        .commands()
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::PushClip(fret_render::ClipShape::Box(clip)) => Some(*clip),
            _ => None,
        })
        .expect("single-line editor clips horizontal overflow");
    assert!(
        !clip
            .resolve(None)
            .contains([bounds.width + 2.0, bounds.height * 0.5]),
        "horizontal overflow must remain clipped"
    );
    assert!(
        clip.resolve(None)
            .contains([bounds.width * 0.5, bounds.height + 4.0]),
        "auto-height single-line input must not vertically clip descenders below cap baseline"
    );
}

#[test]
fn centered_multiline_editor_keeps_first_line_reachable_when_overflowing() {
    let mut tree = UiTree::new();
    let id = tree.spawn(
        NodeKind::Text("line0\nline1\nline2\nline3\nline4\nline5".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(32.0);
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    let mut config = fret_core::text::TextEditConfig::default();
    config.multiline = true;
    tree.set_text_input(id, Some(config));
    assert!(tree.set_text_vertical_align(id, Some(TextVerticalAlign::Center)));
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut cache, 1.0));
    assert!(tree.set_focus_in(id, id));
    let caret = tree.ime_query(id, &mut cache).unwrap().cursor_area;
    let bounds = tree.bounds(id).unwrap();
    assert!(
        caret.y >= bounds.y && caret.y + caret.height <= bounds.y + bounds.height,
        "first-line caret {caret:?} must stay visible inside centered overflowing editor {bounds:?}"
    );
}

#[test]
fn semantic_runs_stay_node_local_during_ancestor_translation_motion() {
    use fret_core::behaviors::{Animation, KeyframeTrack, MotionProperty};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(240.0);
            s.height = Length::Px(120.0);
        }),
    );
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.padding = fret_core::layout::EdgeInsets::all(Length::Px(20.0));
            }),
        )
        .unwrap();
    let label = tree
        .spawn_child(panel, NodeKind::Text("Close".into()), NodeStyle::default())
        .unwrap();
    let mut cache = TextLayoutCache::new();
    cache.register_font_bytes(font_test_data::AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])).with_text(&mut cache, 1.0));

    let settled_runs = cache.semantic_runs(&tree, label).unwrap();
    assert_eq!(settled_runs.len(), 1);
    assert!(settled_runs[0].bounds.x.abs() < 1e-3);

    let slide = Animation {
        duration: 0.4,
        tracks: vec![
            KeyframeTrack::new(
                MotionProperty::TranslateX,
                vec![(0.0, UiValue::F64(40.0)), (1.0, UiValue::F64(0.0))],
            )
            .unwrap(),
        ],
        ..Animation::default()
    };
    tree.set_animation(panel, Some(slide));
    let _ = tree.tick_animations(0.1);
    let moving_runs = cache.semantic_runs(&tree, label).unwrap();
    assert_eq!(
        moving_runs[0].bounds, settled_runs[0].bounds,
        "AccessKit TextRun bounds must remain relative to the text node during ancestor motion"
    );
}
