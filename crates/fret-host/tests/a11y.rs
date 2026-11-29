use std::sync::Arc;

use accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Role, TextPosition,
    TextSelection, TreeId, TreeUpdate, Uuid,
};
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EditPhase, InputEvent, NodeId, NodeKind, NodeStyle,
    PathId, UiAction, UiTree, UiValue, WriteBinding,
    behaviors::{Layer, LayerKind},
    layout::Display,
    paint::extract_draw_list,
    semantics::{
        SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsNumeric,
        SemanticsRole,
    },
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_host::a11y::{Accessibility, ActionResult};
use fret_host::{
    dock::SurfaceId,
    session::{HostApp, HostedSurface},
};
use fret_render::{DrawList, Rect, UiSurface};
use fret_widgets::primitives::Widgets;

fn access_id(id: NodeId) -> AccessId {
    AccessId(id.semantics_id())
}

fn node(update: &TreeUpdate, id: AccessId) -> &Node {
    &update.nodes.iter().find(|(key, _)| *key == id).unwrap().1
}

fn contains(update: &TreeUpdate, id: NodeId) -> bool {
    update.nodes.iter().any(|(key, _)| *key == access_id(id))
}

fn spawn_box(tree: &mut UiTree) -> NodeId {
    tree.spawn(NodeKind::Box, NodeStyle::default())
}

fn spawn_input(tree: &mut UiTree, parent: NodeId, value: &str) -> NodeId {
    let input = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(parent, input).unwrap();
    tree.set_text_input(input, true);
    input
}

fn update(
    bridge: &mut Accessibility,
    tree: &mut UiTree,
    root: NodeId,
    text: &TextLayoutCache,
) -> TreeUpdate {
    let updates = bridge.update(tree, root, text, 1.0, TreeId::ROOT);
    let [update]: [TreeUpdate; 1] = updates.try_into().unwrap();
    update
}

fn request(id: NodeId, action: Action, data: Option<ActionData>) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: access_id(id),
        data,
    }
}

#[test]
fn inactive_publication_preserves_dirty_nodes_and_active_publication_is_incremental() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let sibling = spawn_box(&mut tree);
    let button = spawn_box(&mut tree);
    tree.append_child(root, sibling).unwrap();
    tree.append_child(root, button).unwrap();
    tree.set_click_action(button, ActionId(1));
    let mut bridge = Accessibility::default();
    let text = TextLayoutCache::new();
    tree.clear_dirty();
    assert!(
        bridge
            .update(&mut tree, root, &text, 1.0, TreeId::ROOT)
            .is_empty()
    );
    assert!(tree.a11y_dirty().contains_key(button));

    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, root, &text);
    let window = first.tree.as_ref().unwrap().root;
    assert_eq!(first.focus, window);
    assert_eq!(node(&first, window).role(), Role::Window);
    assert_eq!(node(&first, window).children(), &[access_id(root)]);
    assert_eq!(node(&first, access_id(button)).role(), Role::Button);
    assert!(node(&first, access_id(button)).supports_action(Action::Click));
    assert!(tree.a11y_dirty().is_empty());

    tree.set_bounds(button, Rect::new(12.0, 8.0, 40.0, 16.0));
    tree.clear_dirty();
    let delta = update(&mut bridge, &mut tree, root, &text);
    assert!(delta.tree.is_none());
    assert_eq!(delta.nodes.len(), 1);
    let button_node = node(&delta, access_id(button));
    assert_eq!(
        button_node.bounds(),
        Some(accesskit::Rect::new(0.0, 0.0, 40.0, 16.0))
    );
    assert_eq!(
        button_node
            .transform()
            .map(|transform| transform.transform_rect_bbox(button_node.bounds().unwrap())),
        Some(accesskit::Rect::new(12.0, 8.0, 52.0, 24.0))
    );
    assert!(
        bridge
            .update(&mut tree, root, &text, 1.0, TreeId::ROOT)
            .is_empty()
    );

    bridge.set_active(false);
    tree.set_bounds(sibling, Rect::new(0.0, 4.0, 6.0, 8.0));
    assert!(
        bridge
            .update(&mut tree, root, &text, 1.0, TreeId::ROOT)
            .is_empty()
    );
    assert!(tree.a11y_dirty().contains_key(sibling));
    bridge.set_active(true);
    assert!(update(&mut bridge, &mut tree, root, &text).tree.is_some());
}

#[test]
fn scroll_and_transform_project_incrementally_across_ten_thousand_text_rows() {
    use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
    use fret_core::layout::{FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree};
    use fret_core::{PointerId, Transform2d};

    #[derive(Default)]
    struct Changes(usize);

    impl TreeChangeHandler for Changes {
        fn node_added(&mut self, _: &NodeRef) {
            panic!("geometry updates must preserve topology");
        }
        fn node_removed(&mut self, _: &NodeRef) {
            panic!("geometry updates must preserve topology");
        }
        fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {
            self.0 += 1;
        }
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    }

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(128.0),
            height: Length::Px(80.0),
            flex_direction: FlexDirection::Column,
            overflow: Overflow::Scroll,
            ..Default::default()
        },
    );
    let rows: Vec<_> = (0..10_000)
        .map(|i| {
            let id = tree.spawn(
                NodeKind::Text(format!("Row {i}").into()),
                NodeStyle {
                    height: Length::Px(20.0),
                    flex_shrink: 0.0,
                    ..Default::default()
                },
            );
            tree.append_child(root, id).unwrap();
            id
        })
        .collect();
    layout_tree(
        &mut tree,
        ViewportMetrics::new((128.0, 80.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &mut tree, root, &text);
    let root_node = node(&initial, access_id(root));
    assert!(root_node.clips_children());
    let [scroll] = root_node.children() else {
        panic!("expected one scroll projection");
    };
    let scroll = *scroll;
    let contents = node(&initial, scroll).children()[0];
    assert_eq!(node(&initial, contents).children().len(), 10_000);
    let row = rows[2];
    let run = node(&initial, access_id(row)).children()[0];
    assert_eq!(node(&initial, run).role(), Role::TextRun);
    let mut consumer = Tree::new(initial, true);
    let box_for = |consumer: &Tree, id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap()
            .bounding_box()
            .unwrap()
    };
    let original = box_for(&consumer, run);
    assert_eq!(original.y0, 40.0);

    tree.dispatch_input(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            x: 5.0,
            y: 5.0,
            delta: [0.0, 1.0],
        },
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 1.0]);
    let delta = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(delta.nodes.len(), 1);
    let projection = node(&delta, scroll);
    assert_eq!(projection.children(), &[contents]);
    assert_eq!(
        projection.transform(),
        Some(&Affine::translate((0.0, -1.0)))
    );
    let mut changes = Changes::default();
    consumer.update_and_process_changes(delta, &mut changes);
    assert_eq!(changes.0, 1);
    assert_eq!(box_for(&consumer, access_id(row)).y0, 39.0);
    assert_eq!(
        box_for(&consumer, run),
        original + accesskit::Vec2::new(0.0, -1.0)
    );

    tree.set_transform(
        root,
        Transform2d {
            translate: [3.0, 4.0],
            ..Default::default()
        },
    )
    .unwrap();
    let delta = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(delta.nodes.len(), 1);
    assert_eq!(node(&delta, access_id(root)).children(), &[scroll]);
    consumer.update_and_process_changes(delta, &mut changes);
    assert_eq!(changes.0, 2);
    assert_eq!(
        box_for(&consumer, run),
        original + accesskit::Vec2::new(3.0, 3.0)
    );
}

#[test]
fn moving_and_hiding_subtrees_updates_parents_and_external_label_references() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let left = spawn_box(&mut tree);
    let right = spawn_box(&mut tree);
    let branch = spawn_box(&mut tree);
    let label = tree.spawn(NodeKind::Text("Name".into()), NodeStyle::default());
    tree.append_child(root, left).unwrap();
    tree.append_child(root, right).unwrap();
    tree.append_child(branch, label).unwrap();
    tree.set_semantics(
        left,
        Some(SemanticsNode {
            labelled_by: Some(label),
            ..Default::default()
        }),
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, root, &text);
    assert!(!contains(&first, branch));
    assert!(node(&first, access_id(left)).labelled_by().is_empty());

    tree.append_child(left, branch).unwrap();
    let mounted = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(
        node(&mounted, access_id(left)).children(),
        &[access_id(branch)]
    );
    assert_eq!(
        node(&mounted, access_id(left)).labelled_by(),
        &[access_id(label)]
    );
    assert_eq!(node(&mounted, access_id(label)).value(), Some("Name"));

    tree.append_child(right, branch).unwrap();
    let moved = update(&mut bridge, &mut tree, root, &text);
    assert!(node(&moved, access_id(left)).children().is_empty());
    assert_eq!(
        node(&moved, access_id(right)).children(),
        &[access_id(branch)]
    );
    assert!(!contains(&moved, root));

    tree.set_semantics(
        branch,
        Some(SemanticsNode {
            flags: SemanticsFlags::DEBUG_OVERLAY,
            ..Default::default()
        }),
    );
    tree.set_text(label, "Debug only").unwrap();
    let hidden = update(&mut bridge, &mut tree, root, &text);
    assert!(node(&hidden, access_id(left)).labelled_by().is_empty());
    assert!(node(&hidden, access_id(right)).children().is_empty());
    assert!(!contains(&hidden, branch) && !contains(&hidden, label));
    assert!(hidden.nodes.iter().all(|(id, _)| id.0 >> 63 == 0));

    tree.set_semantics(branch, None);
    let shown = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(
        node(&shown, access_id(right)).children(),
        &[access_id(branch)]
    );
    assert_eq!(
        node(&shown, access_id(left)).labelled_by(),
        &[access_id(label)]
    );
    assert_eq!(node(&shown, access_id(label)).value(), Some("Debug only"));

    tree.set_style(
        branch,
        NodeStyle {
            display: Display::None,
            ..Default::default()
        },
    )
    .unwrap();
    let hidden = update(&mut bridge, &mut tree, root, &text);
    assert!(node(&hidden, access_id(right)).children().is_empty());
    assert!(!contains(&hidden, branch));
    tree.set_style(branch, NodeStyle::default()).unwrap();
    update(&mut bridge, &mut tree, root, &text);

    assert!(tree.remove_subtree(branch));
    let removed = update(&mut bridge, &mut tree, root, &text);
    assert!(node(&removed, access_id(left)).labelled_by().is_empty());
    assert!(node(&removed, access_id(right)).children().is_empty());
    assert!(!contains(&removed, branch) && !contains(&removed, label));
    assert!(tree.remove_subtree(root));
    let removed_root = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(removed_root.nodes.len(), 1);
    assert!(node(&removed_root, window_id(&first)).children().is_empty());
}

fn window_id(update: &TreeUpdate) -> AccessId {
    update.tree.as_ref().unwrap().root
}

#[test]
fn scroll_updates_preserve_child_topology_and_labels_in_the_same_frame() {
    use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
    use fret_core::{
        PointerId,
        layout::{FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree},
    };

    struct IgnoreChanges;
    impl TreeChangeHandler for IgnoreChanges {
        fn node_added(&mut self, _: &NodeRef) {}
        fn node_removed(&mut self, _: &NodeRef) {}
        fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    }

    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let panel = spawn_box(&mut tree);
    let label = tree.spawn(NodeKind::Text("Panel name".into()), NodeStyle::default());
    let child = spawn_box(&mut tree);
    let spacer = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            height: Length::Px(100.0),
            flex_shrink: 0.0,
            ..Default::default()
        },
    );
    tree.append_child(root, panel).unwrap();
    tree.append_child(root, label).unwrap();
    tree.append_child(panel, spacer).unwrap();
    tree.append_child(panel, child).unwrap();
    tree.set_semantics(
        panel,
        Some(SemanticsNode {
            role: SemanticsRole::Button,
            labelled_by: Some(label),
            ..Default::default()
        }),
    );
    tree.set_style(
        panel,
        NodeStyle {
            width: Length::Px(100.0),
            height: Length::Px(50.0),
            flex_direction: FlexDirection::Column,
            overflow: Overflow::Scroll,
            ..Default::default()
        },
    )
    .unwrap();
    layout_tree(
        &mut tree,
        ViewportMetrics::new((100.0, 100.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &mut tree, root, &text);
    let window = window_id(&initial);
    let scroll = node(&initial, access_id(panel)).children()[0];
    let contents = node(&initial, scroll).children()[0];
    let mut consumer = Tree::new(initial, true);

    let publish = |bridge: &mut Accessibility, tree: &mut UiTree, consumer: &mut Tree| {
        let delta = update(bridge, tree, root, &text);
        let ids: std::collections::HashSet<_> = delta.nodes.iter().map(|(id, _)| id).collect();
        assert_eq!(ids.len(), delta.nodes.len());
        consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    };
    let scroll_to = |tree: &mut UiTree, offset: f32| {
        let delta = offset - tree.scroll_offset(panel)[1];
        tree.dispatch_input(
            root,
            InputEvent::Wheel {
                id: PointerId::Mouse,
                x: 5.0,
                y: 5.0,
                delta: [0.0, delta],
            },
        );
        assert_eq!(tree.scroll_offset(panel), [0.0, offset]);
        assert_eq!(
            tree.a11y_dirty().get(panel),
            Some(&fret_core::semantics::A11yChange::Transform)
        );
    };
    let parent = |consumer: &Tree, id| {
        consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .and_then(|node| node.parent())
            .map(|node| node.locate().0)
    };
    let projected_label = |consumer: &Tree| {
        consumer
            .state()
            .node_by_tree_local_id(access_id(panel), TreeId::ROOT)
            .unwrap()
            .label()
    };

    for (display, offset, expected_parent) in [
        (Display::None, 1.0, None),
        (Display::Flex, 2.0, Some(contents)),
    ] {
        tree.set_style(
            child,
            NodeStyle {
                display,
                ..Default::default()
            },
        )
        .unwrap();
        scroll_to(&mut tree, offset);
        publish(&mut bridge, &mut tree, &mut consumer);
        assert_eq!(parent(&consumer, access_id(child)), expected_parent);
        assert_eq!(projected_label(&consumer).as_deref(), Some("Panel name"));
    }

    scroll_to(&mut tree, 3.0);
    tree.open_layer(Layer {
        root: child,
        kind: LayerKind::Popover,
        anchor: None,
        light_dismiss: false,
        block_shortcuts: false,
        hide_on_close: false,
    })
    .unwrap();
    publish(&mut bridge, &mut tree, &mut consumer);
    assert_eq!(parent(&consumer, access_id(child)), Some(window));
    assert!(tree.close_layer(child));
    publish(&mut bridge, &mut tree, &mut consumer);

    for (flag, offset) in [(SemanticsFlags::SECRET, 4.0), (SemanticsFlags::HIDDEN, 6.0)] {
        tree.set_semantics(
            label,
            Some(SemanticsNode {
                flags: flag,
                ..Default::default()
            }),
        );
        scroll_to(&mut tree, offset);
        publish(&mut bridge, &mut tree, &mut consumer);
        assert_eq!(projected_label(&consumer), None);
        tree.set_semantics(label, None);
        scroll_to(&mut tree, offset + 1.0);
        publish(&mut bridge, &mut tree, &mut consumer);
        assert_eq!(projected_label(&consumer).as_deref(), Some("Panel name"));
    }
    assert!(tree.remove_subtree(label));
    scroll_to(&mut tree, 8.0);
    publish(&mut bridge, &mut tree, &mut consumer);
    assert_eq!(projected_label(&consumer), None);
    assert_eq!(parent(&consumer, access_id(label)), None);
}

#[test]
fn accessibility_focuses_and_edits_a_different_root_from_the_last_pointer_event() {
    use fret_core::PointerId;
    let mut tree = UiTree::new();
    let first = spawn_box(&mut tree);
    let second = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, second, "before");
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &mut tree, second, &text);
    let move_mouse = InputEvent::PointerMove {
        id: PointerId::Mouse,
        x: 1.0,
        y: 1.0,
        delta: [1.0, 1.0],
    };
    tree.dispatch_input(first, move_mouse.clone());
    assert_eq!(
        bridge.action(&mut tree, request(input, Action::Focus, None)),
        ActionResult::Handled
    );
    assert_eq!(tree.focused(), Some(input));
    assert!(tree.is_text_editing(input));

    tree.dispatch_input(first, move_mouse);
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                input,
                Action::SetValue,
                Some(ActionData::Value("更新".into()))
            )
        ),
        ActionResult::Handled
    );
    assert_eq!(tree.kind(input), Some(&NodeKind::Text("更新".into())));
    assert!(tree.is_text_editing(input));
}

#[test]
fn disabled_read_only_text_does_not_offer_accessible_selection() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let editor = spawn_input(&mut tree, root, "selectable");
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let text = TextLayoutCache::new();
    for disabled in [false, true] {
        let mut flags = SemanticsFlags::READ_ONLY;
        flags.set(SemanticsFlags::DISABLED, disabled);
        tree.set_semantics(
            editor,
            Some(SemanticsNode {
                flags,
                ..Default::default()
            }),
        );
        let delta = update(&mut bridge, &mut tree, root, &text);
        let projected = node(&delta, access_id(editor));
        assert_eq!(projected.is_disabled(), disabled);
        assert_eq!(
            projected.supports_action(Action::SetTextSelection),
            !disabled
        );
        let selection = *projected.text_selection().unwrap();
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    editor,
                    Action::SetTextSelection,
                    Some(ActionData::SetTextSelection(selection))
                )
            ),
            if disabled {
                ActionResult::Ignored
            } else {
                ActionResult::Handled
            }
        );
    }
}

#[test]
fn an_unblocking_popover_accepts_accesskit_actions_above_a_trapped_modal_or_menu() {
    use fret_core::behaviors::FocusScope;

    for kind in [LayerKind::Modal, LayerKind::Menu] {
        let mut tree = UiTree::new();
        let root = spawn_box(&mut tree);
        let background = spawn_input(&mut tree, root, "background");
        let modal = spawn_box(&mut tree);
        let blocked = spawn_input(&mut tree, modal, "behind");
        tree.set_focus_scope(
            modal,
            FocusScope {
                trap: true,
                ..Default::default()
            },
        );
        tree.open_layer(Layer {
            root: modal,
            kind,
            anchor: None,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        })
        .unwrap();
        assert_eq!(tree.focused(), Some(blocked));
        let popover = spawn_box(&mut tree);
        let editor = spawn_input(&mut tree, popover, "front");
        tree.open_layer(Layer {
            root: popover,
            kind: LayerKind::Popover,
            anchor: Some(blocked),
            light_dismiss: false,
            block_shortcuts: false,
            hide_on_close: false,
        })
        .unwrap();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        update(&mut bridge, &mut tree, root, &TextLayoutCache::new());
        assert_eq!(
            bridge.action(&mut tree, request(editor, Action::Focus, None)),
            ActionResult::Handled
        );
        assert_eq!(tree.focused(), Some(editor));
        assert!(tree.is_text_editing(editor));
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    editor,
                    Action::SetValue,
                    Some(ActionData::Value("new".into()))
                )
            ),
            ActionResult::Handled
        );
        assert_eq!(tree.kind(editor), Some(&NodeKind::Text("new".into())));
        assert_eq!(
            bridge.action(
                &mut tree,
                request(
                    background,
                    Action::SetValue,
                    Some(ActionData::Value("unexpected".into()))
                )
            ),
            ActionResult::Ignored
        );
        assert_eq!(
            tree.kind(background),
            Some(&NodeKind::Text("background".into()))
        );
        assert!(tree.close_layer(popover));
        assert_eq!(tree.focused(), Some(blocked));
    }
}

#[test]
fn detached_modal_enters_and_leaves_the_native_root() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let dialog = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, dialog, "modal");
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, root, &text);
    assert!(!contains(&first, dialog));
    tree.open_layer(Layer {
        root: dialog,
        kind: LayerKind::Modal,
        anchor: None,
        light_dismiss: false,
        block_shortcuts: true,
        hide_on_close: false,
    })
    .unwrap();
    let opened = update(&mut bridge, &mut tree, root, &text);
    let window = window_id(&first);
    assert_eq!(
        node(&opened, window).children(),
        &[access_id(root), access_id(dialog)]
    );
    assert!(node(&opened, access_id(dialog)).is_modal());
    assert_eq!(opened.focus, access_id(input));
    assert!(tree.close_layer(dialog));
    let closed = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(node(&closed, window).children(), &[access_id(root)]);
    assert_eq!(closed.focus, window);
    assert!(!contains(&closed, dialog) && !contains(&closed, input));
}

#[test]
fn splits_visual_lines_into_grapheme_runs_and_round_trips_selection() {
    let value = format!("{} e\u{301} {} 👩‍🚀\r\n猫", "a".repeat(251), "x".repeat(10));
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut text = TextLayoutCache::new();
    let fonts = text.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    tree.set_bounds(input, Rect::new(10.0, 15.0, 16_000.0, 300.0));
    tree.set_focus(Some(input));
    let end = value[..value.find('\r').unwrap()].encode_utf16().count();
    assert!(tree.set_text_selection_utf16(input, [252, end]));
    extract_draw_list(&tree, root, &mut text, 1.0, &mut DrawList::new());

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &mut tree, root, &text);
    let input_node = node(&initial, access_id(input));
    let &[first, second, last] = input_node.children() else {
        panic!("expected three text runs")
    };
    let runs = [first, second, last].map(|id| node(&initial, id));
    assert!([first, second, last].iter().all(|id| id.0 >> 63 == 1));
    assert!(runs.iter().all(|node| node.role() == Role::TextRun));
    assert!(
        runs.iter()
            .all(|node| node.character_lengths().len() <= usize::from(u8::MAX))
    );
    assert_eq!(
        runs.iter()
            .map(|node| node.value().unwrap())
            .collect::<String>(),
        value
    );
    assert_eq!(runs[0].character_lengths().len(), usize::from(u8::MAX));
    assert_eq!(runs[0].character_lengths()[252], 3);
    assert_eq!(runs[0].word_starts(), &[0, 252, 254]);
    assert!(!runs[1].word_starts().contains(&0));
    assert_eq!(runs[1].character_lengths().last(), Some(&2));
    assert_eq!(runs[0].next_on_line(), Some(second));
    assert_eq!(runs[1].previous_on_line(), Some(first));
    assert_eq!(runs[1].next_on_line(), None);
    assert!(runs[2].bounds().unwrap().y0 > runs[0].bounds().unwrap().y0);
    let selection = *input_node.text_selection().unwrap();
    assert_eq!(
        selection.anchor,
        TextPosition {
            node: first,
            character_index: 252
        }
    );
    assert_eq!(
        selection.focus,
        TextPosition {
            node: second,
            character_index: 11
        }
    );

    let position = TextPosition {
        node: last,
        character_index: 1,
    };
    let reversed = TextSelection {
        anchor: position,
        focus: selection.anchor,
    };
    let action = request(
        input,
        Action::SetTextSelection,
        Some(ActionData::SetTextSelection(reversed)),
    );
    assert_eq!(bridge.action(&mut tree, action), ActionResult::Handled);
    assert_eq!(
        tree.selected_range_utf16(input),
        Some(252..value.encode_utf16().count())
    );
    assert_eq!(tree.text_edit(input).unwrap().caret_utf16(), 252);
    let delta = update(&mut bridge, &mut tree, root, &text);
    assert_eq!(delta.nodes.len(), 1);
    assert_eq!(
        node(&delta, access_id(input)).text_selection(),
        Some(&reversed)
    );
}

#[test]
fn consumer_word_navigation_crosses_full_text_runs_in_both_directions() {
    const WORDS: usize = 102;
    const WORD: &str = "word ";
    // 512 graphemes also put the document end at index 256 with the old chunk size.
    let value = WORD.repeat(WORDS) + "go";
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = update(&mut bridge, &mut tree, root, &TextLayoutCache::new());
    let consumer = accesskit_consumer::Tree::new(initial, true);
    let input = consumer
        .state()
        .node_by_tree_local_id(access_id(input), TreeId::ROOT)
        .unwrap();
    assert!(input.supports_text_ranges());

    let start = input.document_start();
    let end = input.document_end();
    let mut forward = start;
    for word in 1..=WORDS {
        forward = forward.forward_to_word_start();
        assert_eq!(forward.to_global_usv_index(), word * WORD.len());
    }
    assert_eq!(forward.forward_to_word_start(), end);
    assert_eq!(end.forward_to_word_start(), end);

    let mut backward = end;
    for word in (0..=WORDS).rev() {
        backward = backward.biased_to_end().backward_to_word_start();
        assert_eq!(backward.to_global_usv_index(), word * WORD.len());
    }
    assert_eq!(backward, start);
    assert_eq!(start.backward_to_word_start(), start);
}

#[test]
fn a_word_split_at_grapheme_255_has_no_extra_word_boundary() {
    let value = "word ".repeat(50) + "fourteen next";
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, &value);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let update = update(&mut bridge, &mut tree, root, &TextLayoutCache::new());
    let runs = node(&update, access_id(input)).children();
    assert_eq!(node(&update, runs[0]).character_lengths().len(), 255);
    assert_eq!(node(&update, runs[1]).word_starts(), &[4]);
    let consumer = accesskit_consumer::Tree::new(update, true);
    let input = consumer
        .state()
        .node_by_tree_local_id(access_id(input), TreeId::ROOT)
        .unwrap();
    let mut word = input.document_start();
    for _ in 0..50 {
        word = word.forward_to_word_start();
    }
    assert_eq!(word.to_global_usv_index(), 250);
    let next = word.forward_to_word_start();
    assert_eq!(next.to_global_usv_index(), 259);
    assert_eq!(next.backward_to_word_start(), word);
    let mut character = word;
    for i in 251..=257 {
        character = character.forward_to_character_start();
        assert_eq!(character.to_global_usv_index(), i);
    }
}

#[test]
fn inherited_secret_retracts_text_runs_and_author_metadata() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "private value");
    tree.set_semantics(
        input,
        Some(SemanticsNode {
            label: Some("private label".into()),
            description: Some("private description".into()),
            test_id: Some("private id".into()),
            ..Default::default()
        }),
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, root, &text);
    assert!(!node(&first, access_id(input)).children().is_empty());

    tree.set_semantics(
        root,
        Some(SemanticsNode {
            flags: SemanticsFlags::SECRET,
            ..Default::default()
        }),
    );
    let redacted = update(&mut bridge, &mut tree, root, &text);
    let input_node = node(&redacted, access_id(input));
    assert_eq!(input_node.role(), Role::PasswordInput);
    assert!(input_node.children().is_empty() && input_node.text_selection().is_none());
    assert_eq!(
        (
            input_node.label(),
            input_node.value(),
            input_node.description(),
            input_node.author_id()
        ),
        (None, None, None, None)
    );
    assert!(!input_node.supports_action(Action::SetValue));
    let action = request(
        input,
        Action::SetValue,
        Some(ActionData::Value("replacement".into())),
    );
    assert_eq!(bridge.action(&mut tree, action), ActionResult::Ignored);
}

#[test]
fn dispatches_programmatic_actions_and_protects_ime_preedit() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let button = spawn_box(&mut tree);
    tree.append_child(root, button).unwrap();
    tree.set_click_action(button, ActionId(9));
    let input = spawn_input(&mut tree, root, "before");
    let binding = WriteBinding {
        path: PathId(5),
        commit: CommitPolicy::Blur,
    };
    tree.set_write_bindings(input, &[("value".into(), binding)]);
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, root, &text);
    let ActionResult::Widget(widget_request) =
        bridge.action(&mut tree, request(button, Action::Click, None))
    else {
        panic!("expected widget activation");
    };
    assert!(tree.pending_actions().is_empty());
    assert!(Widgets::default().run_semantic_action(&mut tree, root, widget_request));
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::Trigger {
            source: button,
            action: ActionId(9),
            source_kind: ChangeSource::Programmatic,
        }]
    );
    assert_eq!(
        bridge.action(&mut tree, request(input, Action::Focus, None)),
        ActionResult::Handled
    );
    assert_eq!(tree.focused(), Some(input));

    let preedit = |text: &str| InputEvent::ImePreedit {
        text: text.into(),
        selection_utf16: None,
    };
    tree.dispatch_input(root, preedit("編集中"));
    let mark = tree.marked_range_utf16(input).unwrap();
    let set_value = || {
        request(
            input,
            Action::SetValue,
            Some(ActionData::Value("after 🦀".into())),
        )
    };
    let selection = *node(&first, access_id(input)).text_selection().unwrap();
    for action in [
        set_value(),
        request(
            input,
            Action::ReplaceSelectedText,
            Some(ActionData::Value("no".into())),
        ),
        request(
            input,
            Action::SetTextSelection,
            Some(ActionData::SetTextSelection(selection)),
        ),
    ] {
        assert_eq!(bridge.action(&mut tree, action), ActionResult::Ignored);
    }
    assert_eq!(tree.marked_range_utf16(input), Some(mark));
    assert!(tree.pending_actions().is_empty());

    tree.dispatch_input(root, preedit(""));
    assert_eq!(bridge.action(&mut tree, set_value()), ActionResult::Handled);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: input,
            path: binding.path,
            value: UiValue::Str("after 🦀".into()),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        }]
    );
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                input,
                Action::SetTextSelection,
                Some(ActionData::SetTextSelection(selection))
            )
        ),
        ActionResult::Ignored
    );
}

#[test]
fn numeric_actions_validate_capabilities_and_publish_programmatic_binding_changes() {
    let mut tree = UiTree::new();
    let number = spawn_box(&mut tree);
    tree.set_semantics(
        number,
        Some(SemanticsNode {
            role: SemanticsRole::SpinButton,
            actions: SemanticsActions::INCREMENT,
            numeric: Some(SemanticsNumeric {
                value: 9.0,
                min: 0.0,
                max: 10.0,
                step: 2.0,
            }),
            ..Default::default()
        }),
    );
    tree.set_write_bindings(
        number,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Enter,
            },
        )],
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut tree, number, &text);
    let projected = node(&first, access_id(number));
    assert_eq!(projected.numeric_value(), Some(9.0));
    assert!(!projected.supports_action(Action::Decrement));
    assert_eq!(
        bridge.action(&mut tree, request(number, Action::Decrement, None)),
        ActionResult::Ignored
    );
    let invalid = request(
        number,
        Action::SetValue,
        Some(ActionData::NumericValue(f64::NAN)),
    );
    assert_eq!(bridge.action(&mut tree, invalid), ActionResult::Ignored);
    let mut app = SemanticHost::default();
    let mut surface = HostedSurface::new(tree, Default::default(), Widgets::default(), number);
    assert!(surface.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(number, Action::Increment, None)
    ));
    assert_eq!(app.requests.len(), 1);
    assert_eq!(
        surface.tree.pending_actions(),
        &[UiAction::SetPath {
            source: number,
            path: PathId(7),
            value: UiValue::F64(10.0),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        }]
    );
}

#[test]
fn external_controls_receive_validated_semantic_requests_without_write_bindings() {
    let mut tree = UiTree::new();
    let number = spawn_box(&mut tree);
    tree.set_semantics(
        number,
        Some(SemanticsNode {
            role: SemanticsRole::SpinButton,
            actions: SemanticsActions::ACTIVATE
                | SemanticsActions::SET_VALUE
                | SemanticsActions::INCREMENT
                | SemanticsActions::DECREMENT,
            numeric: Some(SemanticsNumeric {
                value: 6.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            }),
            ..Default::default()
        }),
    );
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &mut tree, number, &text);
    for (native, data, action, numeric) in [
        (Action::Click, None, SemanticsActions::ACTIVATE, None),
        (
            Action::Increment,
            None,
            SemanticsActions::INCREMENT,
            Some(7.0),
        ),
        (
            Action::Decrement,
            None,
            SemanticsActions::DECREMENT,
            Some(5.0),
        ),
        (
            Action::SetValue,
            Some(ActionData::NumericValue(12.0)),
            SemanticsActions::SET_VALUE,
            Some(10.0),
        ),
    ] {
        assert_eq!(
            bridge.action(&mut tree, request(number, native, data)),
            ActionResult::Widget(SemanticActionRequest {
                target: number,
                action,
                numeric
            },)
        );
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(
        bridge.action(
            &mut tree,
            request(
                number,
                Action::SetValue,
                Some(ActionData::NumericValue(f64::NAN))
            )
        ),
        ActionResult::Ignored
    );

    let modal = spawn_box(&mut tree);
    tree.open_layer(Layer {
        root: modal,
        kind: LayerKind::Modal,
        anchor: None,
        light_dismiss: false,
        block_shortcuts: true,
        hide_on_close: false,
    })
    .unwrap();
    assert_eq!(
        bridge.action(&mut tree, request(number, Action::Increment, None)),
        ActionResult::Ignored
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn the_host_remeasures_intrinsic_text_after_a_font_change() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("Hello world".into()), NodeStyle::default());
    let mut ui = HostedSurface::new(tree, fret_data::DataStore::new(), Widgets::default(), root);
    let surface = UiSurface::ScreenOverlay {
        width: 400.0,
        height: 80.0,
        scale_factor: 1.0,
    };
    let register = |cache: &mut TextLayoutCache, bytes: &'static [u8]| {
        let fonts = cache.font_collection_mut();
        fonts.clear();
        let family = fonts.register_fonts(Blob::new(Arc::new(bytes)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            family.into_iter().map(|(id, _)| id),
        );
    };
    register(&mut ui.text, ttf_noto_sans::REGULAR);
    ui.layout(surface);
    let original = ui.tree.bounds(root).unwrap().width;
    assert!(original > 0.0);
    ui.tree.clear_dirty();
    ui.tree.clear_a11y_dirty();
    ui.text.font_collection_mut().clear();
    ui.layout(surface);
    assert!((ui.tree.bounds(root).unwrap().width - original).abs() > 0.5);
    assert!(ui.tree.a11y_dirty().contains_key(root));

    let revision = ui.text.font_db_rev();
    ui.text = TextLayoutCache::new();
    ui.text.font_collection_mut().clear();
    register(&mut ui.text, ttf_noto_sans::REGULAR);
    assert_eq!(ui.text.font_db_rev(), revision);
    ui.layout(surface);
    assert_eq!(ui.tree.bounds(root).unwrap().width, original);
}

#[test]
fn native_root_grafts_a_logical_surface_before_focusing_it() {
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let input = spawn_input(&mut tree, root, "floating");
    tree.set_focus(Some(input));
    let text = TextLayoutCache::new();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let tree_id = TreeId(Uuid::from_u128(1));
    let [native, subtree, focus]: [TreeUpdate; 3] = bridge
        .update(&mut tree, root, &text, 2.0, tree_id)
        .try_into()
        .unwrap();
    let native_root = window_id(&native);
    let window = node(&native, native_root);
    let &[graft] = window.children() else {
        panic!("expected a graft")
    };
    assert_eq!((native.tree_id, native.focus), (TreeId::ROOT, native_root));
    assert_eq!(window.role(), Role::Window);
    assert_eq!(window.transform(), Some(&Affine::scale(2.0)));
    assert_eq!(node(&native, graft).tree_id(), Some(tree_id));
    assert!(node(&native, graft).children().is_empty());
    assert_eq!(
        (subtree.tree_id, subtree.focus),
        (tree_id, access_id(input))
    );
    assert_eq!(
        node(&subtree, window_id(&subtree)).children(),
        &[access_id(root)]
    );
    assert_eq!((focus.tree_id, focus.focus), (TreeId::ROOT, graft));
    assert!(focus.tree.is_none() && focus.nodes.is_empty());

    tree.set_bounds(input, Rect::new(4.0, 6.0, 80.0, 20.0));
    let [delta]: [TreeUpdate; 1] = bridge
        .update(&mut tree, root, &text, 2.0, tree_id)
        .try_into()
        .unwrap();
    assert_eq!(delta.tree_id, tree_id);
    assert!(delta.tree.is_none());
    assert!(contains(&delta, input));

    let replacement_id = TreeId(Uuid::from_u128(2));
    let [new_native, new_subtree, _]: [TreeUpdate; 3] = bridge
        .update(&mut tree, root, &text, 2.0, replacement_id)
        .try_into()
        .unwrap();
    assert_eq!(new_native.focus, native_root);
    assert_eq!(node(&new_native, graft).tree_id(), Some(replacement_id));
    assert_eq!(new_subtree.tree_id, replacement_id);
    let mut stale = request(input, Action::Focus, None);
    stale.target_tree = tree_id;
    assert_eq!(bridge.action(&mut tree, stale), ActionResult::Ignored);
}

#[derive(Default)]
struct SemanticHost {
    requests: Vec<SemanticActionRequest>,
    claim: bool,
    finish_gesture: bool,
}

impl HostApp for SemanticHost {
    fn handle_semantic_action(
        &mut self,
        _: SurfaceId,
        ui: &mut HostedSurface,
        action: SemanticActionRequest,
    ) -> bool {
        self.requests.push(action);
        if self.finish_gesture {
            ui.tree.reset_interactive_state(action.target);
        }
        self.claim
    }
}

#[test]
fn host_gets_first_claim_before_all_bound_widget_actions() {
    use SemanticsActions as A;
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    tree.set_semantics(
        root,
        Some(SemanticsNode {
            actions: A::all(),
            numeric: Some(SemanticsNumeric {
                value: 5.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            }),
            ..Default::default()
        }),
    );
    tree.set_event_actions(
        root,
        &[
            ("click".into(), ActionId(1)),
            ("expand".into(), ActionId(2)),
            ("collapse".into(), ActionId(3)),
        ],
    );
    tree.set_write_bindings(
        root,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit: CommitPolicy::Change,
            },
        )],
    );
    let mut ui = HostedSurface::new(tree, Default::default(), Widgets::default(), root);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &mut ui.tree, root, &ui.text);
    let mut app = SemanticHost::default();
    for (native, action, numeric, trigger) in [
        (Action::Click, A::ACTIVATE, None, Some(ActionId(1))),
        (Action::SetValue, A::SET_VALUE, Some(10.0), None),
        (Action::Increment, A::INCREMENT, Some(6.0), None),
        (Action::Decrement, A::DECREMENT, Some(4.0), None),
        (Action::Expand, A::EXPAND, None, Some(ActionId(2))),
        (Action::Collapse, A::COLLAPSE, None, Some(ActionId(3))),
    ] {
        for claim in [true, false] {
            app.claim = claim;
            let data = (native == Action::SetValue).then_some(ActionData::NumericValue(100.0));
            assert!(ui.accessibility_action(
                SurfaceId(1),
                &mut app,
                &bridge,
                request(root, native, data)
            ));
            assert_eq!(
                app.requests.pop(),
                Some(SemanticActionRequest {
                    target: root,
                    action,
                    numeric
                })
            );
            let mut actions = ui.tree.drain_actions();
            if !claim {
                assert_eq!(
                    actions.next(),
                    Some(if let Some(action) = trigger {
                        UiAction::Trigger {
                            source: root,
                            action,
                            source_kind: ChangeSource::Programmatic,
                        }
                    } else {
                        UiAction::SetPath {
                            source: root,
                            path: PathId(7),
                            value: UiValue::F64(numeric.unwrap()),
                            phase: EditPhase::Commit,
                            source_kind: ChangeSource::Programmatic,
                        }
                    })
                );
            }
            assert!(actions.next().is_none());
        }
    }
    ui.tree.set_event_actions(root, &[]);
    assert!(!ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(root, Action::Click, None)
    ));

    use fret_core::{PointerButton, PointerId, input::PointerCapture};
    assert!(ui.tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        target: root,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true
    }));
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(true));
    app.claim = true;
    app.finish_gesture = true;
    assert!(ui.accessibility_action(
        SurfaceId(1),
        &mut app,
        &bridge,
        request(root, Action::Click, None)
    ));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
}

#[test]
fn accessibility_can_close_an_open_dropdown_via_only_its_trigger() {
    use fret_widgets::primitives::{Dropdown, Primitive};
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let mut widgets = Widgets::default();
    let menu = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::Dropdown(Dropdown {
                options: vec!["One".into(), "Two".into()],
                selected: Some(0),
                path: None,
            }),
            Default::default(),
        )
        .unwrap();
    let peer = spawn_box(&mut tree);
    tree.append_child(root, peer).unwrap();
    tree.set_click_action(peer, ActionId(8));
    tree.set_bounds(root, Rect::new(0.0, 0.0, 120.0, 100.0));
    tree.set_bounds(menu, Rect::new(0.0, 0.0, 80.0, 24.0));
    let mut ui = HostedSurface::new(tree, Default::default(), widgets, root);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    update(&mut bridge, &mut ui.tree, root, &ui.text);
    let mut app = SemanticHost::default();
    let click = |id| request(id, Action::Click, None);
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(menu)));
    assert_eq!(
        ui.tree.layers().top_overlay().unwrap().kind,
        LayerKind::Menu
    );
    update(&mut bridge, &mut ui.tree, root, &ui.text);
    assert!(!ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(peer)));
    assert!(ui.accessibility_action(SurfaceId(1), &mut app, &bridge, click(menu)));
    assert!(ui.tree.layers().top_overlay().is_none());
    assert!(ui.tree.pending_actions().is_empty());
    assert_eq!(
        app.requests.iter().map(|r| r.target).collect::<Vec<_>>(),
        [menu, menu]
    );
}

#[test]
fn modal_and_focus_scope_block_every_background_semantic_request() {
    use fret_core::behaviors::FocusScope;
    let mut tree = UiTree::new();
    let root = spawn_box(&mut tree);
    let field = spawn_input(&mut tree, root, "before");
    tree.set_semantics(
        field,
        Some(SemanticsNode {
            actions: SemanticsActions::all(),
            numeric: Some(SemanticsNumeric {
                value: 4.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            }),
            ..Default::default()
        }),
    );
    let trap = spawn_box(&mut tree);
    let inside = spawn_input(&mut tree, trap, "inside");
    tree.append_child(root, trap).unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Widgets::default(), root);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let first = update(&mut bridge, &mut ui.tree, root, &ui.text);
    let selection = *node(&first, access_id(field)).text_selection().unwrap();
    let mut app = SemanticHost {
        claim: true,
        ..Default::default()
    };
    ui.tree.set_focus(Some(inside));
    ui.tree.set_focus_scope(
        trap,
        FocusScope {
            trap: true,
            ..Default::default()
        },
    );
    for modal in [false, true] {
        if modal {
            ui.tree
                .open_layer(Layer {
                    root: trap,
                    kind: LayerKind::Modal,
                    anchor: None,
                    light_dismiss: false,
                    block_shortcuts: true,
                    hide_on_close: false,
                })
                .unwrap();
        }
        for (action, data) in [
            (Action::Click, None),
            (Action::Focus, None),
            (Action::SetValue, Some(ActionData::Value("blocked".into()))),
            (Action::SetValue, Some(ActionData::NumericValue(9.0))),
            (
                Action::SetTextSelection,
                Some(ActionData::SetTextSelection(selection)),
            ),
            (
                Action::ReplaceSelectedText,
                Some(ActionData::Value("blocked".into())),
            ),
            (Action::Increment, None),
            (Action::Decrement, None),
            (Action::Expand, None),
            (Action::Collapse, None),
        ] {
            assert!(
                !ui.accessibility_action(
                    SurfaceId(1),
                    &mut app,
                    &bridge,
                    request(field, action, data)
                ),
                "{action:?}"
            );
        }
        assert_eq!(ui.tree.focused(), Some(inside));
        assert_eq!(ui.tree.kind(field), Some(&NodeKind::Text("before".into())));
        assert!(ui.tree.pending_actions().is_empty());
        assert!(app.requests.is_empty());
    }
}
