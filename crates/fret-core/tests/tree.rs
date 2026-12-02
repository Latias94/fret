use std::sync::Arc;

use fret_core::layout::{Display, EdgeInsets, GridTrack, Length, Overflow};
use fret_core::semantics::{A11yChange, SemanticsRole};
use fret_core::{
    ActionId, ChangeSource, DirtyFlags, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton,
    PointerFilter, PointerId, PseudoState, UiAction, UiTree, UiValue,
};
use fret_render::{Color, Icon, IconPath, IconStyle, Rect};

fn click(tree: &mut UiTree, root: NodeId, x: f32, y: f32) -> Option<NodeId> {
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let _ = tree.dispatch(
        root,
        InputEvent::PointerDown {
            id,
            button,
            point: [x, y],
        },
        Default::default(),
    );
    tree.dispatch(
        root,
        InputEvent::PointerUp {
            id,
            button,
            point: [x, y],
        },
        Default::default(),
    )
    .target
}

#[test]
fn pointer_events_respect_unclipped_overflow_and_structure_dirties_a11y() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0)))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_bounds(Rect::new(12.0, 0.0, 10.0, 10.0)))
        .unwrap();
    let mut a11y = tree.subscribe_a11y();
    tree.append_child(root, child).unwrap();
    assert_eq!(tree.hit_test(root, [15.0, 5.0]), Some(child));
    tree.clear_dirty();
    assert!(a11y.pull(&tree).unwrap().any(|(id, _)| id == root));
    let mut style = tree.style(root).unwrap();
    style.pointer_filter = PointerFilter::IgnoreSelf;
    tree.node_mut(root)
        .and_then(|mut node| node.set_style(style.clone()))
        .unwrap();
    assert_eq!(tree.hit_test(root, [2.0, 5.0]), None);
    assert_eq!(tree.hit_test(root, [15.0, 5.0]), Some(child));
    style.pointer_filter = PointerFilter::IgnoreTree;
    tree.node_mut(root)
        .and_then(|mut node| node.set_style(style.clone()))
        .unwrap();
    assert_eq!(tree.hit_test(root, [15.0, 5.0]), None);
    style.pointer_filter = PointerFilter::Pass;
    style.clip_children = true;
    tree.node_mut(root)
        .and_then(|mut node| node.set_style(style))
        .unwrap();
    assert_eq!(tree.hit_test(root, [15.0, 5.0]), None);
    let mut a11y = tree.subscribe_a11y();
    assert!(tree.remove_subtree(child));
    assert!(a11y.pull(&tree).unwrap().any(|(id, _)| id == root));
}

#[test]
fn dirty_invalidation_stays_local_to_mutated_node() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let label_a = tree.spawn(NodeKind::Text("A".into()), NodeStyle::default());
    let label_b = tree.spawn(NodeKind::Text("B".into()), NodeStyle::default());
    tree.append_child(root, label_a).unwrap();
    tree.append_child(root, label_b).unwrap();
    tree.clear_dirty();

    assert!(tree.dirty_nodes().is_empty());

    tree.node_mut(label_a)
        .and_then(|mut node| node.set_text("A2"))
        .unwrap();
    assert_eq!(tree.dirty_nodes(), &[label_a]);
    assert!(tree.dirty_flags(label_b).is_empty());

    tree.clear_dirty();
    tree.node_mut(label_a)
        .and_then(|mut node| node.set_text("A2"))
        .unwrap();
    assert!(tree.dirty_nodes().is_empty());
}

#[test]
fn background_updates_only_invalidate_paint() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.clear_dirty();
    tree.node_mut(node)
        .and_then(|mut node| node.set_background(Color::WHITE))
        .unwrap();
    assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT);
    tree.clear_dirty();
    tree.node_mut(node)
        .and_then(|mut node| node.set_background(Color::WHITE))
        .unwrap();
    assert!(tree.dirty_nodes().is_empty());
}

#[test]
fn hit_test_and_action_dispatch_work_without_closures() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let btn = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, btn).unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0)))
        .unwrap();
    tree.node_mut(btn)
        .and_then(|mut node| node.set_bounds(Rect::new(20.0, 20.0, 120.0, 40.0)))
        .unwrap();
    tree.set_click_action(btn, Some(ActionId(7)));

    let hit = click(&mut tree, root, 40.0, 35.0);
    assert_eq!(hit, Some(btn));
    assert_eq!(tree.focused(), Some(btn));
    let actions: Vec<_> = tree.drain_actions().collect();
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions[0],
        UiAction::Trigger {
            source,
            action: ActionId(7),
            payload: None,
            source_kind: ChangeSource::Mouse,
            ..
        } if source == btn
    ));
}

#[test]
fn disabled_ancestor_blocks_click_and_preserves_existing_focus() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let leaf = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, leaf).unwrap();
    for node in [root, branch, leaf] {
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 15.0, 15.0)))
            .unwrap();
        tree.set_click_action(node, Some(ActionId(1)));
    }
    tree.set_focus(Some(root));
    tree.set_pseudo_state(branch, PseudoState::DISABLED, true);
    assert_eq!(click(&mut tree, root, 5.0, 5.0), Some(leaf));
    assert_eq!(tree.focused(), Some(root));
    assert_eq!(tree.drain_actions().next(), None);
}

#[test]
fn clicks_focus_the_nearest_candidate_independently_of_the_bubbled_action() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    let parent = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
            style.tab_index = Some(0);
        }),
    );
    let leaf = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, parent).unwrap();
    tree.append_child(parent, leaf).unwrap();
    for node in [root, parent, leaf] {
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 15.0, 15.0)))
            .unwrap();
    }
    tree.set_click_action(root, Some(ActionId(7)));
    assert_eq!(click(&mut tree, root, 5.0, 5.0), Some(leaf));
    assert_eq!(tree.focused(), Some(parent));
    let changed = tree.drain_pseudo_dirty(|_| true).collect::<Vec<_>>();
    assert!(changed.contains(&parent) && changed.contains(&leaf));
    assert!(!tree.pseudo_state(leaf).contains(PseudoState::ACTIVE));
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            source,
            action: ActionId(7),
            payload: None,
            source_kind: ChangeSource::Mouse,
            ..
        }] if *source == root
    ));

    tree.set_focus(None);
    tree.set_click_action(leaf, Some(ActionId(8)));
    assert_eq!(click(&mut tree, root, 5.0, 5.0), Some(leaf));
    assert_eq!(tree.focused(), Some(parent));
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            source,
            action: ActionId(8),
            payload: None,
            source_kind: ChangeSource::Mouse,
            ..
        }] if *source == leaf
    ));
}

#[test]
fn pseudo_drains_are_selective_and_dirty_a11y_only_when_semantic_bits_change() {
    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_pseudo_state(first, PseudoState::DISABLED, true);
    tree.clear_dirty();
    let mut a11y = tree.subscribe_a11y();

    tree.set_pseudo_state(first, PseudoState::DISABLED | PseudoState::HOVERED, true);
    tree.set_pseudo_state(first, PseudoState::ACTIVE, true);
    tree.set_focus(Some(second));
    assert_eq!(tree.dirty_flags(first), DirtyFlags::PAINT);
    let changes: Vec<_> = a11y.pull(&tree).unwrap().map(|(id, _)| id).collect();
    assert!(!changes.contains(&first));
    assert!(changes.contains(&second));
    tree.clear_dirty();

    assert_eq!(
        tree.drain_pseudo_dirty(|id| *id == first)
            .collect::<Vec<_>>(),
        [first]
    );
    assert_eq!(
        tree.drain_pseudo_dirty(|id| *id == second)
            .collect::<Vec<_>>(),
        [second]
    );
    tree.set_pseudo_state(first, PseudoState::ACTIVE, true);
    assert!(tree.drain_pseudo_dirty(|_| true).next().is_none());
    assert!(tree.dirty_nodes().is_empty());
}

#[test]
fn removed_subtrees_leave_no_pending_edits_or_invalidations() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let leaf = tree.spawn(NodeKind::Text("draft".into()), NodeStyle::default());
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, leaf).unwrap();
    tree.set_text_editing(leaf, true);
    tree.set_text_editing(leaf, false);
    tree.set_pseudo_state(leaf, PseudoState::ACTIVE, true);
    let mut a11y = tree.subscribe_a11y();
    assert!(tree.remove_subtree(branch));
    assert_eq!(tree.dirty_nodes(), &[root]);
    assert!(tree.drain_finished_text_edits(|_| true).next().is_none());
    assert!(tree.drain_pseudo_dirty(|_| true).next().is_none());
    let changes: std::collections::HashMap<_, _> = a11y.pull(&tree).unwrap().collect();
    assert_eq!(
        changes,
        [
            (root, A11yChange::Full),
            (branch, A11yChange::Removed),
            (leaf, A11yChange::Removed)
        ]
        .into()
    );
}

#[test]
fn removing_dirty_siblings_repairs_the_remaining_queue_indexes() {
    let mut tree = UiTree::new();
    let [front, middle, tail] = [(); 3].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    assert!(tree.remove_subtree(front));
    assert!(tree.remove_subtree(tail));
    assert_eq!(tree.dirty_nodes(), &[middle]);
    tree.clear_dirty();
    tree.node_mut(middle)
        .and_then(|mut node| node.set_background(Color::WHITE))
        .unwrap();
    assert_eq!(tree.dirty_nodes(), &[middle]);
}

#[test]
fn leaving_text_ends_editing_and_reenables_value_updates() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Text("draft".into()), NodeStyle::default());
    tree.set_text_editing(node, true);
    let value = UiValue::Str("the current value of a long text binding".into());
    assert!(
        !tree
            .node_mut(node)
            .is_ok_and(|mut node| node.apply_property("value", &value))
    );

    tree.node_mut(node)
        .and_then(|mut node| node.set_kind(NodeKind::Box))
        .unwrap();
    assert!(!tree.is_text_editing(node));
    tree.node_mut(node)
        .and_then(|mut node| node.set_text(""))
        .unwrap();
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("value", &value))
    );
    let (Some(NodeKind::Text(actual)), UiValue::Str(expected)) = (tree.kind(node), &value) else {
        panic!("value binding must write a text value");
    };
    assert!(Arc::ptr_eq(&Arc::<str>::from(actual.clone()), expected));
    tree.clear_dirty();
    assert!(
        !tree
            .node_mut(node)
            .is_ok_and(|mut node| node.apply_property("value", &value))
    );
    assert!(tree.dirty_nodes().is_empty());

    tree.set_text_editing(node, true);
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("material", &UiValue::I64(42)))
    );
    assert!(!tree.is_text_editing(node));
}

#[test]
fn unrendered_nodes_do_not_hit_and_only_clipping_stops_their_children() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert_eq!(tree.hit_test(root, [0.0, 0.0]), None);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 0.0, 10.0)))
        .unwrap();
    assert_eq!(tree.hit_test(root, [0.0, 5.0]), None);

    let child = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, child).unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0)))
        .unwrap();
    assert_eq!(tree.hit_test(root, [0.0, 5.0]), Some(child));
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("clip-children", &UiValue::Bool(true)))
    );
    assert_eq!(tree.hit_test(root, [0.0, 5.0]), None);
}

#[test]
fn clipping_style_changes_remain_dirty_until_a11y_acknowledges() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.spawn(NodeKind::Box, NodeStyle::default());
    for (name, value, role) in [
        (
            "scroll-axis",
            UiValue::Str("vertical".into()),
            SemanticsRole::ScrollView,
        ),
        ("clip-children", UiValue::Bool(true), SemanticsRole::Box),
    ] {
        tree.clear_dirty();
        let mut a11y = tree.subscribe_a11y();
        assert!(
            tree.node_mut(node)
                .is_ok_and(|mut node| node.apply_property(name, &value))
        );
        assert!(tree.style(node).unwrap().clips_children());
        assert_eq!(tree.semantic_node(node).unwrap().role, role);
        assert!(tree.dirty_flags(node).contains(DirtyFlags::A11Y));
        tree.clear_dirty();
        assert_eq!(
            a11y.pull(&tree).unwrap().collect::<Vec<_>>(),
            [(node, A11yChange::Full)]
        );
        assert!(
            !tree
                .node_mut(node)
                .is_ok_and(|mut node| node.apply_property(name, &value))
        );
        assert!(!a11y.has_pending(&tree));

        tree.node_mut(node)
            .and_then(|mut node| node.set_style(NodeStyle::default()))
            .unwrap();
        assert_eq!(tree.style(node).unwrap().overflow_y, Overflow::Visible);
        assert!(!tree.style(node).unwrap().clips_children());
        assert_eq!(tree.semantic_node(node).unwrap().role, SemanticsRole::Box);
        assert!(tree.dirty_flags(node).contains(DirtyFlags::A11Y));
        assert_eq!(
            a11y.pull(&tree).unwrap().collect::<Vec<_>>(),
            [(node, A11yChange::Full)]
        );
    }
}

#[test]
fn icon_properties_retain_style_across_path_and_stroke_updates() {
    const PATH: &str = "M4 4H20V20H4Z M8 8H16V16H8Z";
    const LINE: &str = "M4 12H20";
    let mut tree = UiTree::new();
    let icon = Icon::new([]);
    let mut previous_id = icon.id();
    let mut previous = None;
    let node = tree.spawn(NodeKind::Icon(icon), NodeStyle::default());

    for (name, value, expected) in [
        ("fill-rule", "evenodd".into(), None),
        ("stroke-width", 2.into(), None),
        (
            "icon-path",
            PATH.into(),
            Some((PATH, IconStyle::Stroke { width: 2.0 })),
        ),
        (
            "icon-path",
            LINE.into(),
            Some((LINE, IconStyle::Stroke { width: 2.0 })),
        ),
        (
            "stroke-width",
            1.75.into(),
            Some((LINE, IconStyle::Stroke { width: 1.75 })),
        ),
        ("icon-path", UiValue::Null, None),
        (
            "icon-path",
            PATH.into(),
            Some((PATH, IconStyle::Stroke { width: 1.75 })),
        ),
        (
            "stroke-width",
            (-1).into(),
            Some((PATH, IconStyle::Stroke { width: 1.75 })),
        ),
        (
            "stroke-width",
            UiValue::Null,
            Some((PATH, IconStyle::EvenOddFill)),
        ),
        ("fill-rule", "nonzero".into(), Some((PATH, IconStyle::Fill))),
        ("stroke-width", 0.into(), Some((PATH, IconStyle::Fill))),
    ] {
        tree.clear_dirty();
        let changed = previous != expected;
        assert_eq!(
            tree.node_mut(node).unwrap().apply_property(name, &value),
            changed,
            "{name}"
        );
        assert_eq!(
            tree.dirty_flags(node).contains(DirtyFlags::PAINT),
            changed,
            "{name}"
        );
        let Some(NodeKind::Icon(icon)) = tree.kind(node) else {
            panic!("expected an icon");
        };
        let id = icon.id();
        assert_eq!(id != previous_id, changed, "{name}");
        previous_id = id;
        previous = expected;
        match expected {
            Some((data, style)) => {
                assert_eq!(icon.paths().len(), 1, "{name}");
                assert_eq!(
                    (icon.paths()[0].data.as_ref(), icon.paths()[0].style),
                    (data, style),
                    "{name}"
                );
            }
            None => assert!(icon.paths().is_empty(), "{name}"),
        }
        tree.clear_dirty();
        assert!(!tree.node_mut(node).unwrap().apply_property(name, &value));
        assert!(tree.dirty_nodes().is_empty());
        assert!(matches!(tree.kind(node), Some(NodeKind::Icon(icon)) if icon.id() == id));
    }
}

#[test]
fn native_multi_path_icons_ignore_shared_style_edits_until_the_paths_are_replaced() {
    const PATH: &str = "M4 4H20V20H4Z M8 8H16V16H8Z";
    let icon = Icon::new([
        IconPath::new("M4 4H20V20H4Z", IconStyle::Fill),
        IconPath::new("M4 12H20", IconStyle::Stroke { width: 1.0 }),
    ]);
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Icon(icon.clone()), NodeStyle::default());
    let apply =
        |tree: &mut UiTree, name, value| tree.node_mut(node).unwrap().apply_property(name, &value);

    tree.clear_dirty();
    assert!(!apply(&mut tree, "stroke-width", 2.into()));
    assert!(!apply(&mut tree, "fill-rule", "evenodd".into()));
    assert!(!apply(&mut tree, "stroke-linecap", "square".into()));
    assert!(!apply(&mut tree, "stroke-linejoin", "bevel".into()));
    assert!(tree.dirty_nodes().is_empty());
    assert!(matches!(tree.kind(node), Some(NodeKind::Icon(retained))
        if retained == &icon));

    assert!(apply(&mut tree, "icon-path", PATH.into()));
    assert!(matches!(tree.kind(node), Some(NodeKind::Icon(icon))
        if icon.paths() == [IconPath::new(PATH, IconStyle::Fill)]));
    assert!(apply(&mut tree, "stroke-width", 2.into()));
    assert!(matches!(tree.kind(node), Some(NodeKind::Icon(icon))
        if icon.paths() == [IconPath::new(PATH, IconStyle::Stroke { width: 2.0 })]));
}

#[test]
fn grid_property_updates_reuse_tracks_and_mark_exact_dirty_flags() {
    let mut tree = UiTree::new();
    let rows = vec![GridTrack::length(Length::Px(30.0))];
    let columns = vec![GridTrack::length(Length::Px(20.0)), GridTrack::fr(1.0)];
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::Grid;
            style.grid_template_rows = rows.clone();
            style.grid_template_columns = columns.clone();
        }),
    );
    let layout = DirtyFlags::STYLE | DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::HIT;
    for (name, value, flags) in [
        ("opacity", UiValue::F64(0.5), DirtyFlags::PAINT),
        ("width", UiValue::I64(45), layout),
        (
            "pointer-filter",
            UiValue::Str("ignore-tree".into()),
            DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y,
        ),
        (
            "tab-index",
            UiValue::I64(0),
            DirtyFlags::PAINT | DirtyFlags::A11Y,
        ),
        (
            "tab-index",
            UiValue::Null,
            DirtyFlags::PAINT | DirtyFlags::A11Y,
        ),
    ] {
        tree.clear_dirty();
        assert!(
            tree.node_mut(node)
                .is_ok_and(|mut node| node.apply_property(name, &value))
        );
        assert_eq!(tree.dirty_nodes(), &[node]);
        assert_eq!(tree.dirty_flags(node), flags, "{name}");
        let style = tree.style(node).unwrap();
        assert_eq!(style.grid_template_rows, rows);
        assert_eq!(style.grid_template_columns, columns);
        tree.clear_dirty();
        assert!(
            !tree
                .node_mut(node)
                .is_ok_and(|mut node| node.apply_property(name, &value))
        );
        assert!(tree.dirty_nodes().is_empty());
    }
    assert_eq!(tree.style(node).unwrap().width, Length::Px(45.0));
    assert_eq!(tree.style(node).unwrap().tab_index, None);
    assert!(
        !tree
            .node_mut(node)
            .is_ok_and(|mut node| node.apply_property("padding-", &UiValue::I64(45)))
    );
    assert_eq!(tree.style(node).unwrap().padding, EdgeInsets::ZERO);
    tree.node_mut(node)
        .and_then(|mut node| node.edit_style(|_| {}))
        .unwrap();
    assert!(tree.dirty_flags(node).is_empty());
}
