use allocation_counter::measure;
use fret_core::behaviors::{Layer, LayerKind, Tooltip};
use fret_core::layout::{LayoutDirection, LayoutPass, Length, Overflow, Position, ViewportMetrics};
use fret_core::observe::SnapshotMode;
use fret_core::semantics::{
    A11yChange, AriaCurrent, ControlSemantics, HasPopup, LiveAnnouncement, LiveRegion, Orientation,
    SemanticScroll, SemanticsActions as A, SemanticsFlags as F, SemanticsNode, SemanticsRole as R,
    SortDirection, SourceSpan,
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
    let edits: [fn(&mut SemanticsNode); 12] = [
        |sem| sem.live = Some(LiveRegion::Polite),
        |sem| sem.position_in_set = Some(1),
        |sem| sem.size_of_set = Some(1_000),
        |sem| sem.placeholder = Some("Pick a value".into()),
        |sem| sem.orientation = Some(Orientation::Vertical),
        |sem| sem.has_popup = Some(HasPopup::ListBox),
        |sem| sem.properties_mut().valuetext = Some("Medium".into()),
        |sem| sem.properties_mut().required = Some(true),
        |sem| sem.properties_mut().busy = Some(false),
        |sem| sem.properties_mut().sort_direction = Some(SortDirection::Other),
        |sem| sem.properties_mut().keyshortcuts = Some("Alt+G".into()),
        |sem| sem.properties_mut().current = Some(AriaCurrent::Location),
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
fn descriptions_compose_and_retire_independently_of_primary_semantics() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [editor, description, error, tooltip, other_tooltip] = [(); 5].map(|_| {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    tree.node_mut(editor)
        .unwrap()
        .set_semantics(Some(SemanticsNode::default().with(|node| {
            node.set_described_by_targets([description]);
            node.set_labelled_by_targets([description, tooltip, tooltip]);
        })))
        .unwrap();
    let controller = || ControlSemantics {
        role: R::TextInput,
        additional_descriptions: [error, description].into_iter().collect(),
        ..Default::default()
    };
    tree.set_control_semantics(editor, Some(controller()));
    tree.set_control_description_anchor(tooltip, Some(editor));
    tree.set_control_description_anchor(other_tooltip, Some(editor));
    let mut cursor = tree.subscribe_a11y();
    let allocations = measure(|| {
        let resolved = tree.semantic_node(editor).unwrap();
        assert_eq!(resolved.role, R::TextInput);
        assert_eq!(resolved.described_by, Some(description));
        assert!(resolved.labelled_by_targets().eq([description, tooltip]));
        assert!(
            resolved
                .described_by_targets()
                .eq([description, error, tooltip, other_tooltip])
        );
    });
    assert_eq!(allocations.count_total, 0);

    tree.node_mut(description)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::default().with(|node| node.flags = F::SECRET),
        ))
        .unwrap();
    let snapshot = tree.snapshot(SnapshotMode::Public);
    let resolved = &snapshot
        .nodes
        .iter()
        .find(|node| node.id == editor)
        .unwrap()
        .semantics;
    assert_eq!(resolved.described_by, Some(error));
    assert!(
        resolved
            .described_by_targets()
            .eq([error, tooltip, other_tooltip])
    );
    assert_eq!(resolved.labelled_by, Some(tooltip));
    assert!(resolved.labelled_by_targets().eq([tooltip]));

    assert!(tree.remove_subtree(tooltip));
    tree.set_control_semantics(editor, Some(controller()));
    assert!(
        cursor
            .pull(&tree)
            .unwrap()
            .any(|change| change == (editor, A11yChange::Full))
    );
    assert!(
        tree.semantic_node(editor)
            .unwrap()
            .described_by_targets()
            .eq([description, error, other_tooltip])
    );
    tree.set_control_description_anchor(other_tooltip, None);
    assert!(
        tree.semantic_node(editor)
            .unwrap()
            .described_by_targets()
            .eq([description, error])
    );
}

#[test]
fn validation_feedback_composes_with_the_focus_owners_semantics() {
    use fret_core::{PseudoState, semantics::ControlSemantics};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [editor, own_hint, field_hint, error] = [(); 4].map(|_| {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    let mut projection = ControlSemantics {
        role: R::ComboBox,
        actions: A::ACTIVATE,
        described_by: Some(own_hint),
        ..Default::default()
    };
    tree.set_control_semantics(editor, Some(projection.clone()));
    let mut feedback = ControlSemantics {
        additional_descriptions: [field_hint, error].into_iter().collect(),
        state: PseudoState::INVALID,
        ..Default::default()
    };
    feedback.properties_mut().required = Some(true);
    feedback.properties_mut().error_message = Some(error);
    tree.set_control_semantic_feedback(editor, Some(feedback));

    projection.label = Some("Filter".into());
    tree.set_control_semantics(editor, Some(projection));
    let semantic = tree.semantic_node(editor).unwrap();
    assert_eq!(semantic.role, R::ComboBox);
    assert!(semantic.actions.contains(A::ACTIVATE));
    assert!(semantic.flags.contains(F::INVALID));
    assert!(
        semantic
            .described_by_targets()
            .eq([own_hint, field_hint, error])
    );
    assert_eq!(
        semantic.properties.as_ref().unwrap().error_message,
        Some(error)
    );

    tree.set_control_semantic_feedback(editor, None);
    let semantic = tree.semantic_node(editor).unwrap();
    assert!(!semantic.flags.contains(F::INVALID));
    assert!(semantic.described_by_targets().eq([own_hint]));
    assert!(semantic.properties.is_none());
}

#[test]
fn public_snapshots_clear_validation_links_to_private_targets() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let control = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let message = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut authored = SemanticsNode::new(R::TextInput);
    authored.properties_mut().error_message = Some(message);
    tree.node_mut(control)
        .unwrap()
        .set_semantics(Some(authored))
        .unwrap();
    let snapshot = |tree: &UiTree| {
        tree.snapshot(SnapshotMode::Public)
            .nodes
            .into_iter()
            .find(|node| node.id == control)
            .unwrap()
            .semantics
    };
    assert_eq!(
        snapshot(&tree).properties.unwrap().error_message,
        Some(message)
    );
    for flags in [F::SECRET, F::AGENT_HIDDEN, F::HIDDEN] {
        tree.node_mut(message)
            .unwrap()
            .set_semantics(Some(
                SemanticsNode::default().with(|node| node.flags = flags),
            ))
            .unwrap();
        assert!(snapshot(&tree).properties.is_none());
    }
    assert_eq!(
        tree.authored_semantics(control)
            .unwrap()
            .properties
            .as_ref()
            .unwrap()
            .error_message,
        Some(message)
    );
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
                node.properties_mut().valuetext = Some("private alternate value".into());
                node.properties_mut().keyshortcuts = Some("private shortcut".into());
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

    let error = tree.spawn(NodeKind::Text("Required".into()), NodeStyle::default());
    let mut authored = tree.authored_semantics(field).unwrap().clone();
    authored.properties_mut().required = Some(true);
    authored.properties_mut().error_message = Some(error);
    tree.node_mut(field)
        .unwrap()
        .set_semantics(Some(authored))
        .unwrap();
    let redacted = tree.semantic_node(field).unwrap();
    let properties = redacted.properties.unwrap();
    assert_eq!(properties.required, Some(true));
    assert_eq!(properties.error_message, Some(error));
    assert_eq!(properties.valuetext, None);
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

#[test]
fn announcement_history_is_bounded_per_surface_and_leaves_node_state_untouched() {
    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let node_cursor = tree.subscribe_a11y();
    let mut lagged = tree.subscribe_a11y_announcements(first);
    let mut fast = tree.subscribe_a11y_announcements(first);
    let mut other = tree.subscribe_a11y_announcements(second);
    tree.clear_dirty();
    let fingerprint = tree.snapshot(SnapshotMode::Public).fingerprint();
    tree.announce(second, "Unrelated surface", LiveRegion::Assertive);
    assert!(!lagged.has_pending(&tree));
    for index in 0..40 {
        let message = index.to_string();
        tree.announce(first, &message, LiveRegion::Polite);
        let [announcement]: [LiveAnnouncement; 1] = fast.pull(&tree).try_into().unwrap();
        assert_eq!(announcement.text, message);
    }
    let mut late = tree.subscribe_a11y_announcements(first);
    assert!(late.pull(&tree).is_empty());
    assert!(!lagged.has_pending(&UiTree::new()));
    assert!(lagged.pull(&UiTree::new()).is_empty());
    let latest = lagged.pull(&tree);
    assert_eq!(latest.len(), 32);
    for (announcement, index) in latest.iter().zip(8..40) {
        assert_eq!(announcement.text, index.to_string());
    }
    assert!(lagged.pull(&tree).is_empty());
    let other = other.pull(&tree);
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].text, "Unrelated surface");
    assert_eq!(other[0].priority, LiveRegion::Assertive);
    assert!(!node_cursor.has_pending(&tree));
    assert!(tree.dirty_nodes().is_empty());
    assert_eq!(
        tree.snapshot(SnapshotMode::Public).fingerprint(),
        fingerprint
    );
}

#[test]
fn announcements_discard_private_hidden_and_recycled_surface_messages() {
    let mut tree = UiTree::new();
    let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
    let surface = tree
        .spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut cursor = tree.subscribe_a11y_announcements(surface);
    for flags in [F::SECRET, F::HIDDEN, F::DEBUG_OVERLAY] {
        tree.announce(surface, "While still public", LiveRegion::Polite);
        tree.node_mut(parent)
            .unwrap()
            .set_semantics(Some(
                SemanticsNode::default().with(|node| node.flags = flags),
            ))
            .unwrap();
        assert!(cursor.pull(&tree).is_empty());
        tree.announce(surface, "While unavailable", LiveRegion::Assertive);
        tree.node_mut(parent).unwrap().set_semantics(None).unwrap();
        assert!(!cursor.has_pending(&tree));
    }
    tree.announce(surface, "Before identity rotation", LiveRegion::Polite);
    tree.rotate_semantic_ids(surface);
    assert!(cursor.pull(&tree).is_empty());
    tree.announce(surface, "After identity rotation", LiveRegion::Assertive);
    assert_eq!(cursor.pull(&tree)[0].text, "After identity rotation");
    drop(cursor);
    assert_eq!(
        measure(|| tree.announce(
            surface,
            "An unsubscribed surface retains no messages",
            LiveRegion::Polite
        ))
        .count_total,
        0
    );
}
