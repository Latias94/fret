use fret_core::layout::{
    AlignItems, AvailableSpace, Direction, Display, EdgeInsets, FlexDirection, GridTrack,
    JustifyContent, LayoutPass, Length, Overflow, Position, RootSizing, SafeEdge, Size,
    ViewportMetrics,
};
use fret_core::text::{ResolvedTextStyle, TextStyle};
use fret_core::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::Rect;

#[test]
fn popup_maximum_width_reflows_text_and_flex_without_freezing_height() {
    use fret_core::layout::FlexWrap;
    use fret_core::text::TextLayoutCache;

    let mut tree = UiTree::new();
    let text_node = tree.spawn(
        NodeKind::Text("xx xx xx xx xx".into()),
        NodeStyle::default(),
    );
    tree.node_mut(text_node)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| style.wrap = true)))
        })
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
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([width, 220.0]))
                .for_root(
                    id,
                    RootSizing::Intrinsic {
                        max: Some([width, 220.0]),
                    },
                )
                .with_text(text, 1.0),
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
fn popup_caps_do_not_modify_a_shared_base_style() {
    use fret_core::text::TextLayoutCache;

    let mut tree = UiTree::new();
    let style = NodeStyle::default().with(|style| {
        style.width = Length::Px(300.0);
        style.height = Length::Px(64.0);
        style.max_width = Length::Percent(75.0);
    });
    let popup = tree.spawn(NodeKind::Box, style.clone());
    let sibling = tree.spawn(NodeKind::Box, style);
    let metrics = ViewportMetrics::new([200.0, 130.0]);
    let mut text = TextLayoutCache::new();
    tree.layout(
        LayoutPass::new(metrics)
            .for_root(sibling, RootSizing::Surface)
            .with_text(&mut text, 1.0),
    );
    for (margin, expected) in [(20.0, 120.0), (40.0, 90.0)] {
        let max = Some(metrics.size.map(|extent| extent - 2.0 * margin));
        tree.layout(
            LayoutPass::new(metrics)
                .for_root(popup, RootSizing::Intrinsic { max })
                .with_text(&mut text, 1.0),
        );
        assert_eq!(tree.bounds(popup).unwrap().width, expected);
        assert_eq!(tree.bounds(sibling).unwrap().width, 150.0);
    }
    tree.layout(
        LayoutPass::new(metrics)
            .for_root(popup, RootSizing::Surface)
            .with_text(&mut text, 1.0),
    );
    assert_eq!(tree.bounds(popup).unwrap().width, 150.0);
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
    let mut view = ViewportMetrics::new([400.0, 100.0]);
    view.safe_area.left = 18.0;
    view.safe_area.top = 8.0;
    tree.layout(LayoutPass::new(view));
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 200.0, 80.0)));
    assert_eq!(tree.bounds(first), Some(Rect::new(20.0, 20.0, 90.0, 10.0)));
    assert_eq!(tree.bounds(second).unwrap().x, 110.0);
    tree.clear_dirty();
    tree.set_root_language(Direction::Rtl, Some("ar".into()));
    view.safe_area.top = 18.0;
    view.root_font_size = 20.0;
    tree.layout(LayoutPass::new(view));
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
    let mut view = ViewportMetrics::new([200.0, 80.0]);
    view.safe_area.left = 8.0;
    view.safe_area.right = 25.0;
    let mut style = tree.style(root).unwrap();
    assert!(style.apply_property(
        "padding-start",
        &UiValue::Length(Length::SafeInset(SafeEdge::InlineStart, 2.0))
    ));
    assert!(style.apply_property(
        "padding-end",
        &UiValue::Length(Length::SafeInset(SafeEdge::InlineEnd, 3.0))
    ));
    tree.node_mut(root)
        .and_then(|mut node| node.set_style(style))
        .unwrap();

    let fixed = |_, _: &NodeKind, _: ResolvedTextStyle<'_>, _, _| Size::ZERO;
    tree.layout(LayoutPass::new(view).with_measure(&mut { fixed }));
    assert_eq!(tree.bounds(label), Some(Rect::new(10.0, 0.0, 122.0, 10.0)));

    tree.set_root_language(Direction::Rtl, None);
    tree.layout(LayoutPass::new(view).with_measure(&mut { fixed }));
    assert_eq!(tree.bounds(label), Some(Rect::new(51.0, 0.0, 122.0, 10.0)));
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("padding-left", &UiValue::I64(5)))
    );
    tree.layout(LayoutPass::new(view).with_measure(&mut { fixed }));
    assert_eq!(tree.bounds(label), Some(Rect::new(45.0, 0.0, 128.0, 10.0)));
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("padding-left", &UiValue::Null))
    );
    assert_eq!(tree.style(root).unwrap().padding.left, None);
    tree.layout(LayoutPass::new(view).with_measure(&mut { fixed }));
    assert_eq!(tree.bounds(label), Some(Rect::new(51.0, 0.0, 122.0, 10.0)));

    view.safe_area.right = 21.0;
    tree.layout(LayoutPass::new(view).with_measure(&mut { fixed }));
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
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(
            &mut |node, _, _, known, available| {
                let probe = (node, known, available);
                assert!(!probes.contains(&probe), "repeated leaf probe");
                probes.push(probe);
                Size::ZERO
            },
        ),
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
    tree.node_mut(root)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.padding = EdgeInsets::all(Length::Px(5.0));
                style.gap = Length::Px(7.0);
            })
        })
        .unwrap();
    tree.node_mut(column)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.flex_direction = FlexDirection::Column;
                style.padding = EdgeInsets::all(Length::Px(2.0));
                style.gap = Length::Px(4.0);
            })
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

    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.flex_direction = FlexDirection::Column))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(column), Some(Rect::new(5.0, 22.0, 30.0, 40.0)));
    assert_eq!(tree.bounds(bottom), Some(Rect::new(7.0, 34.0, 8.0, 6.0)));
}

#[test]
fn insertion_removal_and_reparenting_update_the_mirror() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 100.0, 50.0);
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.gap = Length::Px(3.0)))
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
    tree.node_mut(other)
        .and_then(|mut node| {
            node.edit_style(|style| style.padding = EdgeInsets::all(Length::Px(5.0)))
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
    tree.node_mut(root)
        .and_then(|mut node| {
            node.edit_style(|style| style.padding = EdgeInsets::all(Length::Px(5.0)))
        })
        .unwrap();
    let scroller = fixed_box(&mut tree, 150.0, 50.0);
    tree.node_mut(scroller)
        .and_then(|mut node| {
            node.edit_style(|style| {
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
                style.padding = EdgeInsets::all(Length::Px(2.0));
            })
        })
        .unwrap();
    let panel = fixed_box(&mut tree, 60.0, 30.0);
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.clip_children = true;
                style.justify_content = JustifyContent::CENTER;
                style.align_items = AlignItems::START;
            })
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

    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(&mut { measure_text }),
    );
    assert_eq!(tree.bounds(label), Some(Rect::new(32.0, 7.0, 10.0, 8.0)));
    tree.clear_dirty();
    tree.node_mut(label)
        .and_then(|mut node| node.set_text("abc"))
        .unwrap();
    tree.clear_dirty();
    let mut measured = false;
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(
            &mut |id, kind, style, known, available| {
                assert_eq!(id, label);
                measured = true;
                measure_text(id, kind, style, known, available)
            },
        ),
    );

    assert!(measured);
    assert_eq!(tree.bounds(label), Some(Rect::new(22.0, 7.0, 30.0, 8.0)));
    assert_eq!(tree.bounds(panel), Some(Rect::new(7.0, 7.0, 60.0, 30.0)));
    tree.mark_dirty(sibling, DirtyFlags::PAINT);
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(&mut |_, _, _, _, _| {
            panic!("clean layout must reuse the previous result")
        }),
    );

    tree.node_mut(panel)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(70.0)))
        .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(&mut { measure_text }),
    );
    assert_eq!(tree.bounds(sibling).unwrap().x, 77.0);

    tree.node_mut(root)
        .and_then(|mut node| {
            node.edit_style(|style| style.padding = EdgeInsets::all(Length::Px(8.0)))
        })
        .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(&mut { measure_text }),
    );
    assert_eq!(tree.bounds(label), Some(Rect::new(30.0, 10.0, 30.0, 8.0)));
}

#[test]
fn contained_solve_keeps_the_parents_percentage_basis() {
    let mut tree = UiTree::new();
    let root = fixed_box(&mut tree, 240.0, 100.0);
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(40.0);
                style.clip_children = true;
                style.padding.start = Length::Percent(10.0);
            }),
        )
        .unwrap();
    let label = tree
        .spawn_child(panel, NodeKind::Text("a".into()), NodeStyle::default())
        .unwrap();
    let measure = |_, kind: &NodeKind, _: ResolvedTextStyle<'_>, _, _| match kind {
        NodeKind::Text(text) => Size {
            width: text.len() as f32 * 10.0,
            height: 8.0,
        },
        _ => Size::ZERO,
    };
    let metrics = ViewportMetrics::new([240.0, 100.0]);
    tree.layout(LayoutPass::new(metrics).with_measure(&mut { measure }));
    assert_eq!(tree.bounds(label).unwrap().x, 24.0);

    tree.node_mut(label)
        .and_then(|mut node| node.set_text("abc"))
        .unwrap();
    tree.layout(LayoutPass::new(metrics).with_measure(&mut { measure }));
    assert_eq!(tree.content_bounds(panel).unwrap().x, 24.0);
    assert_eq!(tree.bounds(label).unwrap().x, 24.0);
    assert_eq!(tree.bounds(label).unwrap().width, 30.0);
}

#[test]
fn fixed_leaf_cache_reuses_custom_measurement_and_preserves_overflow() {
    use std::cell::Cell;

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(40.0);
            style.overflow_x = Overflow::Scroll;
        }),
    );
    let measured = fixed_box(&mut tree, 20.0, 20.0);
    let sibling = fixed_box(&mut tree, 20.0, 20.0);
    tree.append_child(root, measured).unwrap();
    tree.append_child(root, sibling).unwrap();
    let probes = Cell::new(0);
    let intrinsic_width = Cell::new(190.0);
    let measure = |id, _: &NodeKind, _: ResolvedTextStyle<'_>, _, _| {
        if id == measured {
            probes.set(probes.get() + 1);
            Size {
                width: intrinsic_width.get(),
                height: 10.0,
            }
        } else {
            Size::ZERO
        }
    };
    let metrics = ViewportMetrics::new([100.0, 40.0]);
    tree.layout(LayoutPass::new(metrics).with_measure(&mut { measure }));
    assert!(probes.get() > 0);
    assert_eq!(tree.bounds(measured).unwrap().width, 20.0);
    assert_eq!(tree.scroll_limit(root), [90.0, 0.0]);
    assert!(tree.set_scroll_offset(root, [80.0, 0.0]));

    probes.set(0);
    tree.node_mut(sibling)
        .and_then(|mut node| node.edit_style(|style| style.inset.start = Length::Px(7.0)))
        .unwrap();
    tree.layout(LayoutPass::new(metrics).with_measure(&mut { measure }));
    assert_eq!(tree.bounds(sibling).unwrap().x, 27.0);
    assert_eq!(probes.get(), 0);
    assert_eq!(tree.scroll_limit(root), [90.0, 0.0]);
    assert_eq!(tree.scroll_offset(root), [80.0, 0.0]);

    intrinsic_width.set(60.0);
    tree.mark_dirty(measured, DirtyFlags::LAYOUT);
    tree.layout(LayoutPass::new(metrics).with_measure(&mut { measure }));
    assert!(probes.get() > 0);
    assert_eq!(tree.scroll_limit(root), [0.0, 0.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 0.0]);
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
    tree.node_mut(first)
        .and_then(|mut node| node.edit_style(|style| style.margin.left = Some(Length::Px(2.0))))
        .unwrap();
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let overlay = fixed_box(&mut tree, 8.0, 10.0);
    tree.node_mut(overlay)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.position = Position::Absolute;
                style.inset.right = Some(Length::Px(2.0));
                style.inset.top = Length::Px(4.0);
            })
        })
        .unwrap();
    for child in [first, second, overlay] {
        tree.append_child(root, child).unwrap();
    }

    layout(&mut tree);
    assert_eq!(tree.bounds(first).unwrap().x, 5.0);
    assert_eq!(tree.bounds(second), Some(Rect::new(38.0, 3.0, 159.0, 34.0)));
    assert_eq!(tree.bounds(overlay), Some(Rect::new(190.0, 4.0, 8.0, 10.0)));

    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.width = Length::Px(120.0)))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(second).unwrap().width, 79.0);
    assert_eq!(tree.bounds(overlay).unwrap().x, 110.0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn repeated_grid_tracks_survive_interleaved_trees_and_thread_migration() {
    use fret_core::layout::{GridMax, GridMin, RepetitionCount, TrackSize};

    let grid = |track_length| {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.display = Display::Grid;
                style.width = Length::Px(200.0);
                style.height = Length::Px(40.0);
                style.grid_template_columns = vec![GridTrack::Repeat {
                    count: RepetitionCount::Count(2),
                    tracks: vec![TrackSize {
                        min: GridMin::Length(track_length),
                        max: GridMax::Length(track_length),
                    }],
                    line_names: vec![vec!["first".into()], vec!["last".into()]],
                }];
            }),
        );
        let child = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        (tree, child)
    };
    let (mut first, child) = grid(Length::Rem(2.0));
    let (mut second, other) = grid(Length::Px(53.0));
    assert_eq!(child, other);
    let mut metrics = ViewportMetrics::new([200.0, 80.0]);
    let solve = |tree: &mut UiTree, metrics| tree.layout(LayoutPass::new(metrics));
    solve(&mut first, metrics);
    solve(&mut second, metrics);
    assert_eq!(first.bounds(child).unwrap().width, 32.0);
    assert_eq!(second.bounds(other).unwrap().width, 53.0);

    first.mark_dirty(child, DirtyFlags::LAYOUT);
    solve(&mut first, metrics);
    assert_eq!(first.bounds(child).unwrap().width, 32.0);

    metrics.root_font_size = 22.0;
    let mut first = std::thread::spawn(move || {
        solve(&mut first, metrics);
        assert_eq!(first.bounds(child).unwrap().width, 44.0);
        first
    })
    .join()
    .unwrap();
    first.mark_dirty(child, DirtyFlags::LAYOUT);
    solve(&mut first, metrics);
    assert_eq!(first.bounds(child).unwrap().width, 44.0);
    second.mark_dirty(other, DirtyFlags::LAYOUT);
    solve(&mut second, metrics);
    assert_eq!(second.bounds(other).unwrap().width, 53.0);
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
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_measure(&mut { measure(0.5) }),
    );
    assert_eq!(tree.bounds(root).unwrap().width, 100.0);
    tree.clear_dirty();
    assert!(!tree.has_dirty_visuals());
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([120.0, 100.0])).with_measure(&mut { measure(0.5) }),
    );
    assert_eq!(tree.bounds(root).unwrap().width, 60.0);
    assert!(tree.has_dirty_visuals());
    tree.mark_dirty(root, DirtyFlags::LAYOUT);
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([120.0, 100.0])).with_measure(&mut { measure(0.25) }),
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
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([100.0, 40.0])).with_measure(&mut |_, _, _, _, _| {
            Size {
                width: -5.0,
                height: -2.0,
            }
        }),
    );
    assert_eq!(tree.bounds(root), Some(Rect::new(0.0, 0.0, 0.0, 0.0)));
}

#[test]
fn negative_and_non_finite_styles_and_viewport_collapse_without_panicking() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::Flex;
            style.width = Length::Px(-120.0);
            style.height = Length::Px(f32::INFINITY);
            style.min_width = Length::Px(f32::NAN);
            style.max_height = Length::Px(-10.0);
            style.padding = EdgeInsets::all(Length::Px(-24.0));
            style.gap = Length::Px(-8.0);
            style.overflow_x = Overflow::Scroll;
            style.overflow_y = Overflow::Scroll;
            style.flex_grow = f32::NAN;
            style.flex_shrink = -3.0;
        }),
    );
    let child = tree.spawn(
        NodeKind::Text("Overflow probe".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Percent(-50.0);
            style.padding = EdgeInsets::all(Length::Percent(-20.0));
        }),
    );
    tree.append_child(root, child).unwrap();

    for size in [[f32::NAN, f32::INFINITY], [-40.0, -10.0], [200.0, 120.0]] {
        let mut metrics = ViewportMetrics::new(size);
        metrics.root_font_size = f32::NAN;
        tree.layout(
            LayoutPass::new(metrics).with_measure(&mut |_, _, _, _, _| Size {
                width: f32::INFINITY,
                height: f32::NAN,
            }),
        );
        for node in [root, child] {
            let bounds = tree.bounds(node).unwrap();
            assert!(
                bounds.x.is_finite()
                    && bounds.y.is_finite()
                    && bounds.width.is_finite()
                    && bounds.height.is_finite()
                    && bounds.width >= 0.0
                    && bounds.height >= 0.0,
                "invalid bounds for {size:?}: {bounds:?}",
            );
        }
    }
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
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| {
                style.font_size = Length::Rem(1.0);
            })))
        })
        .unwrap();
    let mut metrics = ViewportMetrics::new([100.0, 40.0]);
    tree.layout(LayoutPass::new(metrics));
    let bounds = tree.bounds(root);
    tree.clear_dirty();
    metrics.root_font_size = 20.0;
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(root), bounds);
    assert!(tree.has_dirty_visuals());
}
