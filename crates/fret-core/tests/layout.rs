use fret_core::layout::{
    AlignItems, AvailableSpace, Direction, Display, EdgeInsets, FlexDirection, GridTrack,
    JustifyContent, Length, Overflow, Position, SafeEdge, Size, ViewportMetrics, layout_tree,
};
use fret_core::text::{ResolvedTextStyle, TextStyle};
use fret_core::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::Rect;

#[test]
fn popup_maximum_width_reflows_text_and_flex_without_freezing_height() {
    use fret_core::behaviors::Placement;
    use fret_core::layout::{FlexWrap, layout_popup_tree_with_text};
    use fret_core::text::TextLayoutCache;

    let mut tree = UiTree::new();
    let text_node = tree.spawn(
        NodeKind::Text("xx xx xx xx xx".into()),
        NodeStyle::default(),
    );
    tree.set_text_style(
        text_node,
        Some(TextStyle::default().with(|style| style.wrap = true)),
    )
    .unwrap();
    let flex = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.flex_wrap = FlexWrap::Wrap),
    );
    let rows = (0..3)
        .map(|_| {
            let node = fixed_box(&mut tree, 30.0, 15.0);
            tree.append_child(flex, node).unwrap();
            node
        })
        .collect::<Vec<_>>();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let solve = |tree: &mut UiTree, text: &mut TextLayoutCache, id, width| {
        layout_popup_tree_with_text(
            tree,
            ViewportMetrics::new((width, 220.0)),
            id,
            Placement::default(),
            text,
            1.0,
        );
        tree.bounds(id).unwrap()
    };
    let natural = solve(&mut tree, &mut text, text_node, 320.0);
    let wrapped = solve(&mut tree, &mut text, text_node, 85.0);
    assert!(natural.width > 85.0 && wrapped.width <= 85.0);
    assert!(wrapped.height >= 2.0 * natural.height);
    assert_eq!(solve(&mut tree, &mut text, flex, 320.0).height, 15.0);
    let wrapped = solve(&mut tree, &mut text, flex, 70.0);
    assert_eq!(wrapped.height, 30.0);
    assert_eq!(tree.bounds(rows[2]).unwrap().y, 15.0);
}

#[test]
fn responsive_units_and_logical_edges_use_viewport_metrics_and_taffy_rtl() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(50.0);
            style.height = Length::Rem(5.0);
            style.padding = EdgeInsets {
                start: Length::SafeInset(SafeEdge::Left, 2.0),
                top: Length::SafeInset(SafeEdge::Top, 12.0),
                ..EdgeInsets::default()
            };
        }),
    );
    let first = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Percent(50.0);
            style.height = Length::Px(10.0);
        }),
    );
    let second = fixed_box(&mut tree, 10.0, 10.0);
    tree.append_child(root, first).unwrap();
    tree.append_child(root, second).unwrap();
    let mut view = ViewportMetrics::new((400.0, 100.0));
    view.safe_area.left = 18.0;
    view.safe_area.top = 8.0;
    layout_tree(&mut tree, view, |_, _, _, _, _| Size::ZERO);
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 200.0, 80.0)));
    assert_eq!(tree.bounds(first), Some(Rect::new(20.0, 20.0, 90.0, 10.0)));
    assert_eq!(tree.bounds(second).unwrap().x, 110.0);
    tree.clear_dirty();
    tree.set_root_language(Direction::Rtl, Some("ar".into()));
    view.safe_area.top = 18.0;
    view.root_font_size = 20.0;
    layout_tree(&mut tree, view, |_, _, _, _, _| Size::ZERO);
    assert_eq!(tree.bounds(root), Some(Rect::new(200.0, 0.0, 200.0, 100.0)));
    assert_eq!(tree.bounds(first), Some(Rect::new(290.0, 30.0, 90.0, 10.0)));
    assert_eq!(tree.bounds(second).unwrap().x, 280.0);
}

#[test]
fn logical_safe_edges_mirror_and_resurface_after_clearing_physical_overrides() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 160.0, 40.0);
    let label = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Percent(100.0);
            style.height = Length::Px(10.0);
        }),
    );
    tree.append_child(root, label).unwrap();
    let mut view = ViewportMetrics::new((200.0, 80.0));
    view.safe_area.left = 8.0;
    view.safe_area.right = 25.0;
    let mut style = tree.style(root).unwrap().clone();
    assert!(style.apply_property(
        "padding-start",
        &UiValue::Length(Length::SafeInset(SafeEdge::InlineStart, 2.0))
    ));
    assert!(style.apply_property(
        "padding-end",
        &UiValue::Length(Length::SafeInset(SafeEdge::InlineEnd, 3.0))
    ));
    tree.set_style(root, style).unwrap();

    let fixed = |_, _: &NodeKind, _: ResolvedTextStyle<'_>, _, _| Size::ZERO;
    layout_tree(&mut tree, view, fixed);
    assert_eq!(tree.bounds(label), Some(Rect::new(10.0, 0.0, 122.0, 10.0)));

    tree.set_root_language(Direction::Rtl, None);
    layout_tree(&mut tree, view, fixed);
    assert_eq!(tree.bounds(label), Some(Rect::new(51.0, 0.0, 122.0, 10.0)));
    assert!(tree.apply_property(root, "padding-left", &UiValue::I64(5)));
    layout_tree(&mut tree, view, fixed);
    assert_eq!(tree.bounds(label), Some(Rect::new(45.0, 0.0, 128.0, 10.0)));
    assert!(tree.apply_property(root, "padding-left", &UiValue::Null));
    assert_eq!(tree.style(root).unwrap().padding.left, None);
    layout_tree(&mut tree, view, fixed);
    assert_eq!(tree.bounds(label), Some(Rect::new(51.0, 0.0, 122.0, 10.0)));

    view.safe_area.right = 21.0;
    layout_tree(&mut tree, view, fixed);
    assert_eq!(tree.bounds(label), Some(Rect::new(51.0, 0.0, 126.0, 10.0)));
}

fn fixed_box(tree: &mut UiTree, width: f32, height: f32) -> NodeId {
    tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
        }),
    )
}

fn layout(tree: &mut UiTree) {
    let mut probes = Vec::new();
    layout_tree(
        tree,
        ViewportMetrics::new((200.0, 100.0)),
        |node, _, _, known, available| {
            let probe = (node, known, available);
            assert!(!probes.contains(&probe), "repeated leaf probe");
            probes.push(probe);
            Size::ZERO
        },
    );
}

#[test]
fn flex_row_and_column_write_nested_absolute_bounds() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 100.0, 100.0);
    let first = fixed_box(&mut tree, 10.0, 10.0);
    let column = fixed_box(&mut tree, 30.0, 40.0);
    let top = fixed_box(&mut tree, 8.0, 6.0);
    let bottom = fixed_box(&mut tree, 8.0, 6.0);
    tree.style_mut(root, |style| {
        style.padding = EdgeInsets::all(Length::Px(5.0));
        style.gap = Length::Px(7.0);
    })
    .unwrap();
    tree.style_mut(column, |style| {
        style.flex_direction = FlexDirection::Column;
        style.padding = EdgeInsets::all(Length::Px(2.0));
        style.gap = Length::Px(4.0);
    })
    .unwrap();
    tree.append_child(root, first).unwrap();
    tree.append_child(root, column).unwrap();
    tree.append_child(column, top).unwrap();
    tree.append_child(column, bottom).unwrap();

    layout(&mut tree);
    assert_eq!(tree.bounds(column), Some(Rect::new(22.0, 5.0, 30.0, 40.0)));
    assert_eq!(tree.bounds(top), Some(Rect::new(24.0, 7.0, 8.0, 6.0)));
    assert_eq!(tree.bounds(bottom), Some(Rect::new(24.0, 17.0, 8.0, 6.0)));

    tree.style_mut(root, |style| style.flex_direction = FlexDirection::Column)
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(column), Some(Rect::new(5.0, 22.0, 30.0, 40.0)));
    assert_eq!(tree.bounds(bottom), Some(Rect::new(7.0, 34.0, 8.0, 6.0)));
}

#[test]
fn insertion_removal_and_reparenting_update_the_mirror() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 100.0, 50.0);
    tree.style_mut(root, |style| style.gap = Length::Px(3.0))
        .unwrap();
    let first = fixed_box(&mut tree, 10.0, 10.0);
    tree.append_child(root, first).unwrap();
    layout(&mut tree);

    let next = fixed_box(&mut tree, 20.0, 10.0);
    tree.append_child(root, next).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(next), Some(Rect::new(13.0, 0.0, 20.0, 10.0)));

    assert!(tree.remove_subtree(first));
    layout(&mut tree);
    assert_eq!(tree.bounds(first), None);
    assert_eq!(tree.bounds(next), Some(Rect::new(0.0, 0.0, 20.0, 10.0)));

    let other = fixed_box(&mut tree, 100.0, 50.0);
    tree.style_mut(other, |style| {
        style.padding = EdgeInsets::all(Length::Px(5.0))
    })
    .unwrap();
    tree.append_child(other, next).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(next), Some(Rect::new(5.0, 5.0, 20.0, 10.0)));
    assert!(tree.remove_subtree(other));
    layout(&mut tree);
    assert_eq!(tree.len(), 1);
    assert_eq!(tree.bounds(next), None);
}

#[test]
fn contained_edit_remeasures_only_the_changed_branch() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 200.0, 100.0);
    tree.style_mut(root, |style| {
        style.padding = EdgeInsets::all(Length::Px(5.0))
    })
    .unwrap();
    let scroller = fixed_box(&mut tree, 150.0, 50.0);
    tree.style_mut(scroller, |style| {
        (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        style.padding = EdgeInsets::all(Length::Px(2.0));
    })
    .unwrap();
    let panel = fixed_box(&mut tree, 60.0, 30.0);
    tree.style_mut(panel, |style| {
        style.clip_children = true;
        style.justify_content = JustifyContent::CENTER;
        style.align_items = AlignItems::START;
    })
    .unwrap();
    let label = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
    let sibling = fixed_box(&mut tree, 50.0, 30.0);
    let sibling_label = tree.spawn(NodeKind::Text("b".into()), NodeStyle::default());
    tree.append_child(root, scroller).unwrap();
    tree.append_child(scroller, panel).unwrap();
    tree.append_child(scroller, sibling).unwrap();
    tree.append_child(panel, label).unwrap();
    tree.append_child(sibling, sibling_label).unwrap();
    let measure_text = |_: NodeId, kind: &NodeKind, _: ResolvedTextStyle<'_>, _, _| match kind {
        NodeKind::Text(text) => Size {
            width: text.len() as f32 * 10.0,
            height: 8.0,
        },
        _ => Size::ZERO,
    };

    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        measure_text,
    );
    assert_eq!(tree.bounds(label), Some(Rect::new(32.0, 7.0, 10.0, 8.0)));
    tree.clear_dirty();
    tree.set_text(label, "abc").unwrap();
    tree.clear_dirty();
    let mut measured = false;
    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        |id, kind, style, known, available| {
            assert_eq!(id, label);
            measured = true;
            measure_text(id, kind, style, known, available)
        },
    );

    assert!(measured);
    assert_eq!(tree.bounds(label), Some(Rect::new(22.0, 7.0, 30.0, 8.0)));
    assert_eq!(tree.bounds(panel), Some(Rect::new(7.0, 7.0, 60.0, 30.0)));
    tree.mark_dirty(sibling, DirtyFlags::PAINT);
    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        |_, _, _, _, _| panic!("clean layout must reuse the previous result"),
    );

    tree.style_mut(panel, |style| style.width = Length::Px(70.0))
        .unwrap();
    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        measure_text,
    );
    assert_eq!(tree.bounds(sibling).unwrap().x, 77.0);

    tree.style_mut(root, |style| {
        style.padding = EdgeInsets::all(Length::Px(8.0))
    })
    .unwrap();
    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        measure_text,
    );
    assert_eq!(tree.bounds(label), Some(Rect::new(30.0, 10.0, 30.0, 8.0)));
}

#[test]
fn grid_tracks_and_absolute_position_resolve_in_viewport_space() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::Grid;
            style.width = Length::Px(200.0);
            style.height = Length::Px(40.0);
            style.padding = EdgeInsets::all(Length::Px(3.0));
            style.gap = Length::Px(5.0);
            style.grid_template_columns =
                vec![GridTrack::length(Length::Px(30.0)), GridTrack::fr(1.0)];
        }),
    );
    let first = fixed_box(&mut tree, 10.0, 10.0);
    tree.style_mut(first, |style| style.margin.left = Some(Length::Px(2.0)))
        .unwrap();
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let overlay = fixed_box(&mut tree, 8.0, 10.0);
    tree.style_mut(overlay, |style| {
        style.position = Position::Absolute;
        style.inset.right = Some(Length::Px(2.0));
        style.inset.top = Length::Px(4.0);
    })
    .unwrap();
    for child in [first, second, overlay] {
        tree.append_child(root, child).unwrap();
    }

    layout(&mut tree);
    assert_eq!(tree.bounds(first).unwrap().x, 5.0);
    assert_eq!(tree.bounds(second), Some(Rect::new(38.0, 3.0, 159.0, 34.0)));
    assert_eq!(tree.bounds(overlay), Some(Rect::new(190.0, 4.0, 8.0, 10.0)));

    tree.style_mut(root, |style| style.width = Length::Px(120.0))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(second).unwrap().width, 79.0);
    assert_eq!(tree.bounds(overlay).unwrap().x, 110.0);
}

#[test]
fn viewport_resize_and_external_measure_revision_update_a_clean_root() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("a".into()), NodeStyle::default());
    let measure = |scale: f32| {
        move |_, _: &NodeKind, _: ResolvedTextStyle<'_>, _, space: Size<AvailableSpace>| Size {
            width: space.width.into_option().unwrap() * scale,
            height: 8.0,
        }
    };
    layout_tree(
        &mut tree,
        ViewportMetrics::new((200.0, 100.0)),
        measure(0.5),
    );
    assert_eq!(tree.bounds(root).unwrap().width, 100.0);
    tree.clear_dirty();
    assert!(!tree.has_dirty_visuals());
    layout_tree(
        &mut tree,
        ViewportMetrics::new((120.0, 100.0)),
        measure(0.5),
    );
    assert_eq!(tree.bounds(root).unwrap().width, 60.0);
    assert!(tree.has_dirty_visuals());
    tree.mark_dirty(root, DirtyFlags::LAYOUT);
    layout_tree(
        &mut tree,
        ViewportMetrics::new((120.0, 100.0)),
        measure(0.25),
    );
    assert_eq!(tree.bounds(root).unwrap().width, 30.0);
    tree.clear_dirty();
    let _ = tree.remove_subtree(root);
    assert!(tree.dirty_nodes().is_empty());
    assert!(tree.has_dirty_visuals());
}

#[test]
fn negative_leaf_measurements_collapse_without_inverting_overflow() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("Label".into()), NodeStyle::default());
    layout_tree(
        &mut tree,
        ViewportMetrics::new((100.0, 40.0)),
        |_, _, _, _, _| Size {
            width: -5.0,
            height: -2.0,
        },
    );
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 0.0, 0.0)));
}

#[test]
fn viewport_font_scale_can_dirty_paint_without_changing_bounds() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("Label".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(40.0);
        }),
    );
    tree.set_text_style(
        root,
        Some(TextStyle::default().with(|style| {
            style.font_size = Length::Rem(1.0);
        })),
    )
    .unwrap();
    let mut metrics = ViewportMetrics::new((100.0, 40.0));
    layout_tree(&mut tree, metrics, |_, _, _, _, _| Size::ZERO);
    let bounds = tree.bounds(root);
    tree.clear_dirty();
    metrics.root_font_size = 20.0;
    layout_tree(&mut tree, metrics, |_, _, _, _, _| Size::ZERO);
    assert_eq!(tree.bounds(root), bounds);
    assert!(tree.has_dirty_visuals());
}
