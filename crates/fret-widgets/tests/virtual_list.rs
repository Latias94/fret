use fret_core::behaviors::{RowKey, SelectionMode, SelectionModel};
use fret_core::semantics::{SemanticsNode, SemanticsRole};
use fret_core::{NodeKind, NodeStyle, PointerButton, PointerId, UiTree, input::PointerCapture};
use fret_widgets::virtual_list::{
    BandInsert, NodePool, PoolChange, ScrollAnchor, ScrollFrame, SegmentTree, SizeModel,
    VirtualAxis,
};

#[test]
fn viewport_anchor_corrections_only_write_against_the_sampled_offset() {
    use fret_core::{
        layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
        semantics::Orientation,
    };

    let mut tree = UiTree::new();
    let viewport = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            style.flex_direction = FlexDirection::ColumnReverse;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let content = tree
        .spawn_child(
            viewport,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(620.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    };
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(viewport), [0.0, -520.0]);
    assert!(tree.set_scroll_offset(viewport, [0.0, -120.0]));
    let mut axis = VirtualAxis::new(62, 1, SizeModel::Uniform(10.0)).unwrap();
    let sample = |axis: &VirtualAxis, tree: &UiTree| {
        axis.begin_viewport_frame(tree, viewport, Orientation::Vertical, ScrollAnchor::Start)
            .unwrap()
    };
    let mut frame = sample(&axis, &tree);
    let unchanged = axis.plan(&frame, 0, &[], &[]);
    axis.prepend(BandInsert::Uniform(2), &mut frame).unwrap();
    let correction = axis.plan(&frame, 0, &[], &[]);
    assert_eq!(
        (unchanged.scroll_delta, correction.scroll_delta),
        (0.0, 20.0)
    );
    assert!(tree.set_scroll_offset(viewport, [0.0, -170.0]));
    for plan in [unchanged, correction] {
        assert!(!plan.apply_scroll_to_viewport(&mut tree, viewport, Orientation::Vertical));
        assert_eq!(tree.scroll_offset(viewport), [0.0, -170.0]);
    }

    assert!(tree.set_scroll_offset(viewport, [0.0, -500.0]));
    let mut frame = sample(&axis, &tree);
    axis.remove_bands(0..10, &mut frame).unwrap();
    axis.remove_bands(52..54, &mut frame).unwrap();
    let correction = axis.plan(&frame, 0, &[], &[]);
    assert_eq!(
        (correction.scroll_offset, correction.scroll_delta),
        (400.0, -100.0)
    );
    tree.node_mut(content)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(520.0)))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_offset(viewport), [0.0, -420.0]);
    assert!(correction.apply_scroll_to_viewport(&mut tree, viewport, Orientation::Vertical));
    assert_eq!(tree.scroll_offset(viewport), [0.0, -400.0]);
    assert!(!correction.apply_scroll_to_viewport(&mut tree, viewport, Orientation::Vertical));
}

#[test]
fn virtual_viewport_uses_the_padding_box_inside_its_border() {
    use fret_core::{
        layout::{EdgeInsets, LayoutPass, Length, Overflow, ViewportMetrics},
        semantics::Orientation,
    };

    let mut tree = UiTree::new();
    let viewport = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(100.0);
            style.border_width = 10.0;
            style.padding = EdgeInsets::all(Length::Px(5.0));
            style.overflow_y = Overflow::Scroll;
        }),
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    let axis = VirtualAxis::new(100, 1, SizeModel::Uniform(10.0)).unwrap();
    let frame = axis
        .begin_viewport_frame(&tree, viewport, Orientation::Vertical, ScrollAnchor::Start)
        .unwrap();
    assert_eq!(axis.plan(&frame, 0, &[], &[]).visible, 0..8);
}

#[test]
fn shrinking_a_dominant_band_never_loses_its_siblings() {
    let mut tree = SegmentTree::new(vec![3.0, 1e30, 1.0, 7.0, 2.0]).unwrap();
    for _ in 0..50 {
        tree.resize(1, 1.0).unwrap();
        for (band, prefix) in [0.0, 3.0, 4.0, 5.0, 12.0, 14.0].into_iter().enumerate() {
            assert_eq!(tree.prefix(band), prefix);
            assert_eq!(tree.lookup(prefix), band);
        }
        tree.resize(1, 1e30).unwrap();
        assert!(tree.prefix(1) <= tree.prefix(2));
    }
}

#[test]
fn appending_at_a_rounded_f32_scroll_end_keeps_following_it() {
    let mut axis =
        VirtualAxis::new(0, 1, SizeModel::Variable(SegmentTree::new(vec![]).unwrap())).unwrap();
    for count in 1..=100_000 {
        axis.append(BandInsert::Variable(&[0.125])).unwrap();
        assert_eq!(axis.total_size(), f64::from(count) * 0.125);
    }
    let viewport = 201.15;
    let offset = (axis.total_size() - viewport) as f32;
    assert!(f64::from(offset) < axis.total_size() - viewport);
    let frame = axis.begin_frame(f64::from(offset), viewport, ScrollAnchor::End);
    axis.append(BandInsert::Variable(&[0.125, 0.25])).unwrap();
    let end = axis.total_size();
    assert_eq!(axis.plan(&frame, 0, &[], &[]).visible.end, 100_002);
    assert_eq!(axis.plan(&frame, 0, &[], &[]).scroll_offset, end - viewport);
    assert!(
        axis.append(BandInsert::Variable(&[1.0, f64::INFINITY]))
            .is_err()
    );
    assert_eq!(axis.total_size(), end);
}

#[test]
fn recycling_suspends_input_before_binding_the_next_key() {
    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, [1], |_, _| {});
    let node = pool.get(&1).unwrap();
    let child = tree
        .spawn_child(node, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let old_ids = [node, child].map(|node| node.semantics_id());
    tree.node_mut(node)
        .and_then(|mut node| {
            node.set_text("row 0")?;
            node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        })
        .unwrap();
    tree.set_text_input(node, Some(Default::default()));
    tree.set_focus(Some(node));
    let _ = tree.dispatch(
        node,
        fret_core::InputEvent::ImePreedit {
            text: "old".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert!(tree.marked_range_utf16(node).is_some());
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: node,
        cancel_on_escape: true,
        pointer_lock: true,
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    pool.reconcile(&mut tree, [2], |tree, change| {
        assert!(matches!(
            change,
            PoolChange::Bind {
                previous: Some(&1),
                ..
            }
        ));
        for old_id in old_ids {
            assert_eq!(tree.node_for_semantics_id(old_id), None);
        }
        assert_eq!(tree.focused(), None);
        assert!(!tree.is_text_editing(node));
        assert_eq!(
            tree.kind(node),
            Some(&fret_core::NodeKind::Text("row 0".into()))
        );
        assert!(tree.pointer_capture(PointerId::Mouse).is_none());
        assert_eq!(tree.take_pointer_lock_request(), Some(false));
    });
    assert_eq!(pool.get(&2), Some(node));
}

#[test]
fn recycling_a_container_cancels_descendant_blur_edits_and_clears_nested_scroll() {
    use fret_core::{
        CommitPolicy, InputEvent, PathId, WriteBinding,
        layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, [1], |_, _| {});
    let slot = pool.get(&1).unwrap();
    tree.append_child(root, slot).unwrap();
    let scroller = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(30.0);
            style.flex_direction = FlexDirection::Column;
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let field = tree.spawn(
        NodeKind::Text("original".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
            style.height = Length::Px(100.0);
            style.flex_shrink = 0.0;
        }),
    );
    let fallback = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, fallback).unwrap();
    tree.append_child(slot, scroller).unwrap();
    tree.append_child(scroller, field).unwrap();
    tree.set_text_input(field, Some(Default::default()));
    tree.set_write_bindings(
        field,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(0),
                commit: CommitPolicy::Blur,
            },
        )],
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 100.0])));
    let Rect { x, y, .. } = tree.bounds(scroller).unwrap();
    let _ = tree.dispatch(
        scroller,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, 12.0],
            modifiers: Default::default(),
            point: [x + 1.0, y + 1.0],
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(scroller), [0.0, 12.0]);
    tree.set_focus(Some(field));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    assert_eq!(
        tree.kind(field),
        Some(&NodeKind::Text("original draft".into()))
    );

    pool.reconcile(&mut tree, [2], |tree, change| {
        assert!(
            matches!(change, PoolChange::Bind { node, previous: Some(&1), .. } if node == slot)
        );
        assert_eq!(tree.focused(), Some(fallback));
        assert_eq!(tree.kind(field), Some(&NodeKind::Text("original".into())));
        assert_eq!(tree.scroll_offset(scroller), [0.0; 2]);
        assert!(tree.pending_actions().is_empty());
    });
}

#[test]
fn uniform_and_variable_bands_use_half_open_boundaries() {
    let uniform = VirtualAxis::new(13, 3, SizeModel::Uniform(10.0)).unwrap();
    let mut tree = SegmentTree::new(vec![10.0; 5]).unwrap();
    for (offset, band) in [(-1.0, 0), (10.0, 1), (49.5, 4), (50.0, 5)] {
        assert_eq!(uniform.lookup(offset), band);
        assert_eq!(tree.lookup(offset), band);
    }
    assert_eq!(uniform.prefix(usize::MAX), 50.0);
    assert_eq!(tree.resize(1, 3.5), Some(-6.5));
    assert_eq!(tree.prefix(2), 13.5);
    assert_eq!(tree.lookup(13.0), 1);
    for band in 0..=5 {
        assert_eq!(tree.lookup(tree.prefix(band)), band);
    }
    assert_eq!(tree.resize(1, 0.0), None);
    assert_eq!(tree.prefix(5), 43.5);
}

#[test]
fn lanes_sticky_push_off_and_pins_share_a_bounded_window() {
    let mut axis = VirtualAxis::new(25, 3, SizeModel::Uniform(10.0)).unwrap();
    let frame = axis.begin_frame(27.0, 12.0, ScrollAnchor::Start);
    let headers = [0, 9, 24];
    let plan = axis.plan(&frame, 1, &headers, &[24, 24, 8, 25]);
    assert_eq!(plan.visible, 6..12);
    assert_eq!(plan.window, 3..15);
    assert_eq!(plan.pinned_indices, [24, 0]);
    let sticky = plan.sticky.unwrap();
    assert_eq!((sticky.index, sticky.offset), (0, -7.0));
    assert_eq!(plan.indices().count(), 14);

    let frame = axis.begin_frame(30.0, 10.0, ScrollAnchor::Start);
    let plan = axis.plan(&frame, 0, &headers, &[9]);
    assert_eq!(plan.visible, 9..12);
    let sticky = plan.sticky.unwrap();
    assert_eq!((sticky.index, sticky.offset), (9, 0.0));
    assert!(plan.pinned_indices.is_empty());

    let mut frame = axis.begin_frame(80.0, 10.0, ScrollAnchor::Start);
    axis.prepend(BandInsert::Uniform(2), &mut frame).unwrap();
    let plan = axis.plan(&frame, 1, &[], &[]);
    assert_eq!(
        (plan.visible, plan.window, plan.scroll_delta),
        (30..31, 27..31, 20.0)
    );
}

#[test]
fn end_anchor_compensates_prepend_and_resize_in_the_same_frame() {
    let sizes = SizeModel::Variable(SegmentTree::new(vec![10.0; 4]).unwrap());
    let mut axis = VirtualAxis::new(4, 1, sizes).unwrap();
    let mut frame = axis.begin_frame(20.0, 20.0, ScrollAnchor::End);
    axis.prepend(BandInsert::Variable(&[5.0, 7.0]), &mut frame)
        .unwrap();
    axis.resize(5, 15.0).unwrap();
    axis.resize(0, 8.0).unwrap();
    let plan = axis.plan(&frame, 0, &[], &[]);
    assert_eq!((plan.scroll_offset, plan.scroll_delta), (40.0, 20.0));
    assert_eq!(plan.visible, 4..6);

    let mut frame = axis.begin_frame(37.0, 20.0, ScrollAnchor::End);
    axis.resize(5, 1.0).unwrap();
    axis.prepend(BandInsert::Variable(&[12.0]), &mut frame)
        .unwrap();
    axis.resize(6, 15.0).unwrap();
    axis.resize(1, 10.0).unwrap();
    let plan = axis.plan(&frame, 0, &[], &[]);
    assert_eq!((plan.scroll_offset, plan.scroll_delta), (51.0, 14.0));
    assert_eq!(plan.visible, 5..7);
}

#[test]
fn hundred_thousand_rows_keep_only_the_window_resident() {
    let sizes = SizeModel::Variable(SegmentTree::new(vec![10.0; 100_000]).unwrap());
    let mut axis = VirtualAxis::new(100_000, 1, sizes).unwrap();
    axis.resize(42_000, 18.0).unwrap();
    assert_eq!(axis.prefix(42_001), 420_018.0);
    assert_eq!(axis.lookup(420_017.0), 42_000);
    assert_eq!(axis.lookup(420_018.0), 42_001);

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = NodePool::default();
    let mut previous_window = 0..0;
    for (first, expected) in [(100, 14), (101, 14), (50_000, 14), (99_890, 14), (0, 12)] {
        let (leaving, surviving) = (pool.get(&98), pool.get(&100));
        let frame = axis.begin_frame(axis.prefix(first), 100.0, ScrollAnchor::Start);
        let window = axis.plan(&frame, 2, &[], &[]).window;
        let keys = window.clone().rev();
        let mut added = keys.clone().filter(|key| !previous_window.contains(key));
        pool.reconcile(
            &mut tree,
            keys.flat_map(|key| [key, key]),
            |tree, change| {
                if let PoolChange::Bind {
                    key,
                    node,
                    previous,
                } = change
                {
                    assert_eq!(Some(*key), added.next());
                    if let Some(previous) = previous {
                        assert_eq!(tree.key(node), Some(previous.to_string().as_str()));
                    }
                    tree.append_child(root, node).unwrap();
                    tree.node_mut(node)
                        .and_then(|mut node| node.set_key(key.to_string()))
                        .unwrap();
                }
            },
        );
        assert_eq!(added.next(), None);
        previous_window = window;
        assert_eq!(pool.len(), expected);
        assert_eq!(tree.children(root).len(), expected);
        if first == 101 {
            assert_eq!(pool.get(&100).unwrap(), surviving.unwrap());
            assert_eq!(pool.get(&112).unwrap(), leaving.unwrap());
            assert_eq!(pool.get(&98), None);
        }
    }
}

#[test]
fn virtual_item_set_metadata_tracks_insertions_and_recycling() {
    let mut axis = VirtualAxis::new(100_000, 1, SizeModel::Uniform(10.0)).unwrap();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = NodePool::default();
    let publish = |tree: &mut UiTree,
                   pool: &mut NodePool<usize>,
                   axis: &VirtualAxis,
                   frame: &ScrollFrame,
                   prefix| {
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::new(SemanticsRole::ListBox).with(
                    |sem| {
                        sem.size_of_set = Some(axis.item_count());
                    },
                )))
            })
            .unwrap();
        let plan = axis.plan(frame, 0, &[], &[]);
        pool.reconcile(
            tree,
            plan.indices().map(|index| index - prefix),
            |tree, change| {
                if let PoolChange::Bind { key, node, .. } = change {
                    if tree.parent(node) != Some(root) {
                        tree.append_child(root, node).unwrap();
                    }
                    tree.node_mut(node)
                        .and_then(|mut node| node.set_text(key.to_string()))
                        .unwrap();
                }
            },
        );
        for index in plan.indices() {
            pool.set_item_semantics(
                tree,
                &(index - prefix),
                SemanticsRole::Option,
                Some((index, axis.item_count())),
                None,
            )
            .unwrap();
        }
    };
    let mut frame = axis.begin_frame(400_000.0, 10.0, ScrollAnchor::Start);
    publish(&mut tree, &mut pool, &axis, &frame, 0);
    let node = pool.get(&40_000).unwrap();
    let read = |tree: &UiTree, position, count, label| {
        let container = tree.semantic_node(root).unwrap();
        assert_eq!(container.role, SemanticsRole::ListBox);
        assert_eq!(container.size_of_set, Some(count));
        assert_eq!(tree.parent(node), Some(root));
        let sem = tree.semantic_node(node).unwrap();
        assert_eq!(sem.role, SemanticsRole::Option);
        assert_eq!(sem.position_in_set, Some(position));
        assert_eq!(sem.size_of_set, None);
        assert_eq!(sem.label.as_deref(), Some(label));
    };
    read(&tree, 40_001, 100_000, "40000");

    axis.prepend(BandInsert::Uniform(2), &mut frame).unwrap();
    publish(&mut tree, &mut pool, &axis, &frame, 2);
    assert_eq!(pool.get(&40_000), Some(node));
    read(&tree, 40_003, 100_002, "40000");
    let mut a11y = tree.subscribe_a11y();
    publish(&mut tree, &mut pool, &axis, &frame, 2);
    assert!(!a11y.has_pending(&tree));

    let next = axis.begin_frame(400_030.0, 10.0, ScrollAnchor::Start);
    publish(&mut tree, &mut pool, &axis, &next, 2);
    assert_eq!(pool.get(&40_001), Some(node));
    read(&tree, 40_004, 100_002, "40001");

    let _ = a11y.pull(&tree).unwrap().count();
    axis.append(BandInsert::Uniform(1)).unwrap();
    publish(&mut tree, &mut pool, &axis, &next, 2);
    read(&tree, 40_004, 100_003, "40001");
    assert!(a11y.pull(&tree).unwrap().map(|(id, _)| id).eq([root]));
}

#[test]
fn pinned_focus_and_keyed_selection_survive_recycling() {
    let rows = ["focused", "selected", "incoming"].map(RowKey::new);
    let mut selection = SelectionModel::new(SelectionMode::Multiple);
    selection.select(
        rows[1].clone(),
        &rows,
        fret_core::behaviors::SelectionOp::Replace,
    );
    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, rows[..2].iter().cloned(), |_, _| {});
    let focus_row = pool.get(&rows[0]).unwrap();
    let recycled = pool.get(&rows[1]).unwrap();
    let focused = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(focus_row, focused).unwrap();
    tree.set_focus(Some(focused));
    let retained_ids = [focus_row, focused].map(|id| tree.semantics_id(id));
    let old_id = tree.semantics_id(recycled);

    let axis = VirtualAxis::new(rows.len(), 1, SizeModel::Uniform(10.0)).unwrap();
    let frame = axis.begin_frame(20.0, 10.0, ScrollAnchor::Start);
    let plan = axis.plan(&frame, 0, &[], &[0]);
    let keys = plan.indices().map(|i| rows[i].clone());
    pool.reconcile(&mut tree, keys, |_, _| {});
    assert_eq!(pool.get(&rows[0]), Some(focus_row));
    assert_eq!(pool.get(&rows[2]), Some(recycled));
    assert_eq!(tree.focused(), Some(focused));
    assert_eq!(
        retained_ids.map(|id| tree.node_for_semantics_id(id)),
        [Some(focus_row), Some(focused)]
    );
    assert_eq!(pool.get(&rows[1]), None);
    assert!(selection.contains("selected"));
    assert!(!selection.contains("incoming"));

    let incoming_id = tree.semantics_id(recycled);
    assert_ne!(incoming_id, old_id);
    pool.reconcile(&mut tree, rows[..2].iter().cloned(), |tree, _| {
        assert_eq!(tree.node_for_semantics_id(incoming_id), None);
    });
    assert_eq!(pool.get(&rows[1]), Some(recycled));
    let returned_id = tree.semantics_id(recycled);
    assert_ne!(returned_id, old_id);
    assert_ne!(returned_id, incoming_id);
    assert_eq!(tree.node_for_semantics_id(returned_id), Some(recycled));
    pool.reconcile(&mut tree, [rows[0].clone()], |_, _| {});
    assert_eq!(tree.node_for_semantics_id(returned_id), None);
}

#[test]
fn rebinding_a_recycled_slot_revokes_actionable_descendant_ids_before_binding() {
    use fret_core::{ActionId, UiAction, semantics::SemanticsActions};

    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, ['A'], |_, _| {});
    let slot = pool.get(&'A').unwrap();
    let cell = tree
        .spawn_child(slot, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let button = tree
        .spawn_child(cell, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(button)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(SemanticsRole::Button)))
        .unwrap();
    tree.set_click_action(button, Some(ActionId(1)));
    let before = tree.semantics_id(button);
    assert_eq!(tree.node_for_semantics_id(before), Some(button));

    pool.reconcile(&mut tree, ['B'], |tree, change| {
        assert!(matches!(
            change,
            PoolChange::Bind {
                previous: Some('A'),
                ..
            }
        ));
        assert_eq!(tree.node_for_semantics_id(before), None);
        tree.set_click_action(button, Some(ActionId(2)));
    });
    assert_eq!(pool.get(&'B'), Some(slot));
    assert_eq!(tree.children(cell), [button]);
    assert_eq!(tree.node_for_semantics_id(before), None);
    let after = tree.semantics_id(button);
    assert_ne!(before, after);
    let target = tree.node_for_semantics_id(after).unwrap();
    assert!(tree.semantic_action_allowed(slot, target, SemanticsActions::ACTIVATE));
    assert!(tree.activate_semantic(slot, target));
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            action: ActionId(2),
            ..
        }]
    ));
}
