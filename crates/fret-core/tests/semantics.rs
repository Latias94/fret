use allocation_counter::measure;
use fret_core::behaviors::{Layer, LayerKind, Tooltip};
use fret_core::layout::{LayoutDirection, LayoutPass, Length, Overflow, Position, ViewportMetrics};
use fret_core::observe::SnapshotMode;
use fret_core::semantics::{
    A11yChange, HasPopup, LiveRegion, Orientation, SemanticScroll, SemanticsActions as A,
    SemanticsFlags as F, SemanticsNode, SemanticsRole as R, SourceSpan,
};
use fret_core::text::TextEditConfig;
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, DirtyFlags, EditMode, EditPhase, EventKind, InputEvent,
    NodeKind, NodeStyle, PathId, PointerId, SeatId, UiAction, UiTree, WriteBinding,
};
use fret_render::Rect;

fn sized(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

#[test]
fn authored_metadata_survives_resolution_and_changes_the_semantic_fingerprint() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let option = tree
        .spawn_child(node, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let list = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut semantics = SemanticsNode::new(R::ComboBox);
    tree.node_mut(node)
        .and_then(|mut node| node.set_semantics(Some(semantics.clone())))
        .unwrap();
    let mut cursor = tree.subscribe_a11y();
    let edits: [fn(&mut SemanticsNode); 6] = [
        |sem| sem.live = Some(LiveRegion::Polite),
        |sem| sem.position_in_set = Some(1),
        |sem| sem.size_of_set = Some(1_000),
        |sem| sem.placeholder = Some("Pick a value".into()),
        |sem| sem.orientation = Some(Orientation::Vertical),
        |sem| sem.has_popup = Some(HasPopup::ListBox),
    ];
    for edit in edits {
        let previous = tree.snapshot(SnapshotMode::Public).fingerprint();
        edit(&mut semantics);
        tree.node_mut(node)
            .and_then(|mut node| node.set_semantics(Some(semantics.clone())))
            .unwrap();
        assert_eq!(tree.semantic_node(node).unwrap(), semantics);
        assert_ne!(tree.snapshot(SnapshotMode::Public).fingerprint(), previous);
        assert!(cursor.pull(&tree).unwrap().eq([(node, A11yChange::Full)]));
    }
    semantics.active_descendant = Some(option);
    semantics.controls = vec![list];
    semantics.owns = vec![option];
    semantics.described_by = Some(list);
    tree.node_mut(node)
        .and_then(|mut node| node.set_semantics(Some(semantics.clone())))
        .unwrap();
    assert_eq!(tree.semantic_node(node).unwrap(), semantics);
    assert_eq!(R::from_name("combobox"), Some(R::ComboBox));
    assert_eq!(R::from_name("radio"), Some(R::RadioButton));
    assert_eq!(R::from_name("row"), Some(R::Row));
    assert_eq!(R::from_name("cell"), Some(R::Cell));
}

#[test]
fn multiline_role_comes_from_edit_config_and_secret_metadata_is_redacted() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let field = tree
        .spawn_child(
            root,
            NodeKind::Text("secret\ntext".into()),
            NodeStyle::default(),
        )
        .unwrap();
    tree.set_text_input(field, Some(TextEditConfig::default()));
    assert_eq!(tree.semantic_node(field).unwrap().role, R::TextInput);
    tree.set_text_input(
        field,
        Some(TextEditConfig::default().with(|config| config.multiline = true)),
    );
    assert_eq!(
        tree.semantic_node(field).unwrap().role,
        R::MultilineTextInput
    );
    let span = SourceSpan {
        file_id: 1,
        start: 4,
        len: 10,
    };
    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::TextInput).with(|node| {
                node.label = Some("private".into());
                node.placeholder = Some("private hint".into());
                node.live = Some(LiveRegion::Assertive);
                node.active_descendant = Some(root);
                node.controls.push(root);
                node.owns.push(root);
                node.described_by = Some(root);
                node.source_span = Some(span);
            })))
        })
        .unwrap();
    let public = tree.semantic_node(field).unwrap();
    assert_eq!(public.role, R::MultilineTextInput);
    assert_eq!(public.value.as_deref(), Some("secret\ntext"));
    assert!(public.actions.contains(A::EDIT_TEXT | A::SET_VALUE));

    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|node| node.flags = F::SECRET),
            ))
        })
        .unwrap();
    let redacted = tree.semantic_node(field).unwrap();
    assert_eq!(
        redacted,
        SemanticsNode::new(R::MultilineTextInput).with(|node| {
            node.flags = F::SECRET;
            node.source_span = Some(span);
        })
    );
}

#[test]
fn scroll_actions_reveal_descendants_and_clamp_offsets_on_configured_axes() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        sized(100.0, 50.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let content = tree
        .spawn_child(root, NodeKind::Box, sized(100.0, 300.0))
        .unwrap();
    let item = tree
        .spawn_child(
            content,
            NodeKind::Box,
            sized(40.0, 20.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.top = Length::Px(160.0);
            }),
        )
        .unwrap();
    tree.node_mut(item)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|node| node.actions = A::SET_SCROLL_OFFSET),
            ))
        })
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([300.0, 300.0])));
    assert_eq!(
        tree.semantic_node(root).unwrap().actions,
        A::SET_SCROLL_OFFSET | A::SCROLL_DOWN | A::SCROLL_UP
    );
    assert_eq!(
        tree.semantic_node(item).unwrap().actions,
        A::SCROLL_INTO_VIEW
    );
    assert!(!tree.semantic_action_allowed(content, item, A::SCROLL_INTO_VIEW));
    assert!(!tree.run_semantic_navigation(
        root,
        item,
        A::SET_SCROLL_OFFSET,
        Some(SemanticScroll::Offset([0.0, 10.0]))
    ));
    assert!(!tree.run_semantic_navigation(root, root, A::SCROLL_RIGHT, None));
    assert!(!tree.run_semantic_navigation(root, root, A::SET_SCROLL_OFFSET, None));
    assert!(!tree.run_semantic_navigation(
        root,
        root,
        A::SET_SCROLL_OFFSET,
        Some(SemanticScroll::Offset([0.0, f32::INFINITY]))
    ));
    assert!(tree.run_semantic_navigation(root, item, A::SCROLL_INTO_VIEW, None));
    assert_eq!(tree.scroll_offset(root), [0.0, 130.0]);
    assert!(tree.run_semantic_navigation(root, root, A::SCROLL_DOWN, None));
    assert_eq!(tree.scroll_offset(root), [0.0, 180.0]);
    assert!(tree.run_semantic_navigation(root, root, A::SCROLL_UP, None));
    assert_eq!(tree.scroll_offset(root), [0.0, 130.0]);
    assert!(tree.run_semantic_navigation(root, root, A::SCROLL_DOWN, Some(SemanticScroll::Item)));
    assert_eq!(tree.scroll_offset(root), [0.0, 154.0]);
    assert!(tree.run_semantic_navigation(
        root,
        root,
        A::SET_SCROLL_OFFSET,
        Some(SemanticScroll::Offset([100.0, 900.0]))
    ));
    assert_eq!(tree.scroll_offset(root), [0.0, 250.0]);
    assert!(!tree.run_semantic_navigation(root, root, A::SCROLL_DOWN, None));
}

#[test]
fn horizontal_scroll_directions_use_physical_coordinates_in_rtl() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        sized(100.0, 40.0).with(|style| {
            style.direction = LayoutDirection::Rtl;
            style.overflow_x = Overflow::Scroll;
        }),
    );
    tree.spawn_child(root, NodeKind::Box, sized(300.0, 40.0))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 100.0])));
    assert_eq!(
        tree.semantic_node(root).unwrap().actions,
        A::SET_SCROLL_OFFSET | A::SCROLL_LEFT | A::SCROLL_RIGHT
    );
    assert!(!tree.run_semantic_navigation(root, root, A::SCROLL_RIGHT, None));
    assert!(tree.run_semantic_navigation(root, root, A::SCROLL_LEFT, None));
    assert_eq!(tree.scroll_offset(root), [-100.0, 0.0]);
    assert!(tree.run_semantic_navigation(root, root, A::SCROLL_RIGHT, None));
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
}

#[test]
fn context_menu_bubbles_to_the_nearest_binding_within_the_surface_and_scope() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let group = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let target = tree
        .spawn_child(group, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for (node, bounds) in [
        (root, fret_render::Rect::new(0.0, 0.0, 120.0, 100.0)),
        (group, fret_render::Rect::new(0.0, 0.0, 90.0, 80.0)),
        (target, fret_render::Rect::new(14.0, 21.0, 32.0, 15.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    }
    tree.set_event_actions(root, &[(EventKind::ContextMenu, ActionId(1))]);
    assert!(
        tree.semantic_node(target)
            .unwrap()
            .actions
            .contains(A::SHOW_CONTEXT_MENU)
    );
    assert!(!tree.run_semantic_navigation(group, target, A::SHOW_CONTEXT_MENU, None));
    tree.node_mut(group)
        .and_then(|mut node| node.edit_style(|style| style.stop_propagation = true))
        .unwrap();
    assert!(
        !tree
            .semantic_node(target)
            .unwrap()
            .actions
            .contains(A::SHOW_CONTEXT_MENU)
    );
    assert!(!tree.run_semantic_navigation(root, target, A::SHOW_CONTEXT_MENU, None));
    tree.set_event_actions(group, &[(EventKind::ContextMenu, ActionId(2))]);
    assert!(tree.run_semantic_navigation(root, target, A::SHOW_CONTEXT_MENU, None));
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger {
        source, action: ActionId(2), source_kind: ChangeSource::Programmatic, point: Some([14.0, 36.0]), ..
    }] if *source == group)
    );

    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(!tree.run_semantic_navigation(root, target, A::SHOW_CONTEXT_MENU, None));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn blur_commits_the_primary_editor_and_leaves_other_seats_focused() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree
        .spawn_child(
            root,
            NodeKind::Text("a".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(target, Some(TextEditConfig::default()));
    tree.set_write_bindings(
        target,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(1),
                commit: CommitPolicy::Blur,
            },
        )],
    );
    assert!(
        tree.semantic_node(target)
            .unwrap()
            .actions
            .contains(A::FOCUS | A::BLUR)
    );
    let seat = SeatId(1);
    assert!(tree.set_focus_for_seat(root, seat, target));
    assert!(!tree.run_semantic_navigation(root, target, A::BLUR, None));
    assert!(tree.set_focus_in(root, target));
    assert!(tree.paste_text(root, "b", ChangeSource::Keyboard));
    assert!(!tree.run_semantic_navigation(other, target, A::BLUR, None));
    assert!(tree.run_semantic_navigation(root, target, A::BLUR, None));
    assert_eq!(tree.focused(), None);
    assert_eq!(tree.focused_for_seat(seat), Some(target));
    assert!(matches!(tree.pending_actions(), [UiAction::SetPath {
        mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic, ..
    }] if value.as_str() == Some("ab")));
}

#[test]
fn semantic_tooltip_stays_open_without_hover_and_only_its_anchor_can_hide_it() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let sibling = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let sibling_content = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_tooltip(sibling, Some(Tooltip::new(sibling_content)))
        .unwrap();
    let content = tree.spawn(NodeKind::Text("Details".into()), NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 90.0)))
        .unwrap();
    tree.node_mut(anchor)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 10.0, 50.0, 20.0)))
        .unwrap();
    let mut cursor = tree.subscribe_a11y();
    tree.set_tooltip(anchor, Some(Tooltip::new(content)))
        .unwrap();
    let caps = A::SHOW_TOOLTIP | A::HIDE_TOOLTIP;
    assert!(
        cursor
            .pull(&tree)
            .unwrap()
            .any(|entry| entry == (anchor, A11yChange::Full))
    );
    assert!(tree.semantic_node(anchor).unwrap().actions.contains(caps));
    assert!(!tree.run_semantic_navigation(other, anchor, A::SHOW_TOOLTIP, None));
    assert!(tree.run_semantic_navigation(root, anchor, A::SHOW_TOOLTIP, None));
    assert!(!tree.tick_tooltips(root, 1.0));
    let _ = tree.dispatch(other, InputEvent::WindowFocus(false), Default::default());
    assert!(tree.layers().contains(content));
    assert!(!tree.run_semantic_navigation(other, anchor, A::HIDE_TOOLTIP, None));
    assert!(!tree.run_semantic_navigation(root, sibling, A::HIDE_TOOLTIP, None));
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [20.0, 20.0],
            point: [20.0, 20.0],
        },
        Default::default(),
    );
    assert!(tree.run_semantic_navigation(root, anchor, A::HIDE_TOOLTIP, None));
    assert!(!tree.tick_tooltips(root, 1.0));
    assert!(!tree.layers().contains(content));
    assert_eq!(tree.focused(), None);
    let mut cursor = tree.subscribe_a11y();
    tree.set_tooltip(anchor, None).unwrap();
    assert!(
        cursor
            .pull(&tree)
            .unwrap()
            .any(|entry| entry == (anchor, A11yChange::Full))
    );
    assert!(!tree.semantic_node(anchor).unwrap().actions.intersects(caps));
}

#[test]
fn inactive_a11y_publications_allocate_nothing_before_and_after_subscription() {
    let mut tree = UiTree::new();
    let nodes: Vec<_> = (0..128)
        .map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()))
        .collect();
    let publish = |tree: &mut UiTree| {
        for &node in &nodes {
            tree.mark_dirty(node, DirtyFlags::A11Y);
        }
    };
    tree.clear_dirty();
    assert_eq!(measure(|| publish(&mut tree)).count_total, 0);

    let mut cursor = tree.subscribe_a11y();
    assert!(!cursor.has_pending(&tree));
    publish(&mut tree);
    assert_eq!(cursor.pull(&tree).unwrap().count(), nodes.len());
    drop(cursor);
    tree.clear_dirty();
    assert_eq!(measure(|| publish(&mut tree)).count_total, 0);
    assert!(tree.subscribe_a11y().pull(&tree).unwrap().next().is_none());
}

#[test]
fn accessibility_cursors_merge_geometry_full_updates_and_removal_independently() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 10.0, 12.0)))
        .unwrap();
    let removed = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut first = tree.subscribe_a11y();
    let mut second = tree.subscribe_a11y();

    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(1.0, 0.0, 10.0, 12.0)))
        .unwrap();
    tree.set_click_action(node, Some(ActionId(42)));
    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(2.0, 0.0, 10.0, 12.0)))
        .unwrap();
    tree.set_click_action(removed, Some(ActionId(43)));
    assert!(tree.remove_subtree(removed));
    assert!(first.pull(&UiTree::new()).unwrap().next().is_none());
    tree.clear_dirty();
    let pull = |cursor: &mut fret_core::semantics::A11yCursor, tree: &UiTree| {
        let mut delta: Vec<_> = cursor.pull(tree).unwrap().collect();
        delta.sort_unstable_by_key(|(id, _)| *id);
        delta
    };
    let expected = [(node, A11yChange::Full), (removed, A11yChange::Removed)];
    assert_eq!(pull(&mut first, &tree), expected);
    assert!(!first.has_pending(&tree));

    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(3.0, 0.0, 10.0, 12.0)))
        .unwrap();
    assert_eq!(pull(&mut first, &tree), [(node, A11yChange::Transform)]);
    assert_eq!(pull(&mut second, &tree), expected);
    assert!(!second.has_pending(&tree));
}
