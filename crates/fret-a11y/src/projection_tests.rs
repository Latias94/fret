use accesskit::{Action, Live, Node, NodeId as AccessId, Role, TreeId, TreeUpdate, Uuid};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_core::{
    DirtyFlags, InputEvent, NodeId, NodeKind, NodeStyle, UiTree,
    layout::{FlexDirection, GridTrack, LayoutPass, Length, Overflow, ScrollMode, ViewportMetrics},
    semantics::{
        AriaCurrent, ControlSemantics, LiveRegion, SemanticsFlags as F, SemanticsNode,
        SemanticsNumeric, SemanticsRole, SortDirection,
    },
    text::TextLayoutCache,
};

use super::{Accessibility, GraftTarget, ROOT, SYNTHETIC_BIT};

const WINDOW: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};

fn active_bridge() -> Accessibility {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    bridge
}

fn window_update(bridge: &mut Accessibility, tree: &UiTree, root: NodeId) -> TreeUpdate {
    let [update]: [TreeUpdate; 1] = bridge
        .update(tree, root, &mut TextLayoutCache::new(), WINDOW)
        .try_into()
        .unwrap();
    update
}

fn node(update: &TreeUpdate, id: AccessId) -> &Node {
    &update.nodes.iter().find(|(node, _)| *node == id).unwrap().1
}

fn add_box(tree: &mut UiTree, parent: NodeId) -> NodeId {
    tree.spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap()
}

fn set_semantics(tree: &mut UiTree, id: NodeId, semantics: SemanticsNode) {
    tree.node_mut(id)
        .unwrap()
        .set_semantics(Some(semantics))
        .unwrap();
}

#[test]
fn ordered_relations_export_authored_and_controller_targets() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [field, first, second, description, error, tooltip] =
        std::array::from_fn(|_| add_box(&mut tree, root));
    for (target, role, label) in [
        (description, SemanticsRole::Text, "Enter an email address"),
        (error, SemanticsRole::Alert, "Email address is required"),
        (
            tooltip,
            SemanticsRole::Tooltip,
            "Used for password recovery",
        ),
    ] {
        set_semantics(
            &mut tree,
            target,
            SemanticsNode::new(role).with(|semantics| semantics.label = Some(label.into())),
        );
    }
    set_semantics(
        &mut tree,
        field,
        SemanticsNode::new(SemanticsRole::TextInput).with(|semantics| {
            semantics.set_labelled_by_targets([second, first, second]);
            semantics.set_described_by_targets([description]);
            semantics.properties_mut().error_message = Some(error);
        }),
    );
    tree.set_control_semantics(
        field,
        Some(ControlSemantics {
            role: SemanticsRole::TextInput,
            additional_labels: [first].into_iter().collect(),
            additional_descriptions: [error, description].into_iter().collect(),
            ..Default::default()
        }),
    );
    tree.set_control_description_anchor(tooltip, Some(field));
    let mut bridge = active_bridge();
    let update = window_update(&mut bridge, &tree, root);
    let field = node(&update, bridge.published_id(field).unwrap());
    assert_eq!(
        field.labelled_by(),
        [second, first].map(|id| bridge.published_id(id).unwrap())
    );
    assert_eq!(
        field.described_by(),
        [description, error, tooltip].map(|id| bridge.published_id(id).unwrap())
    );
    assert_eq!(
        field.error_message(),
        Some(bridge.published_id(error).unwrap())
    );
}

#[test]
fn relations_drop_missing_and_removed_targets_in_incremental_updates() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [field, removed, kept, missing] = std::array::from_fn(|_| add_box(&mut tree, root));
    assert!(tree.remove_subtree(missing));
    set_semantics(
        &mut tree,
        field,
        SemanticsNode::default().with(|semantics| {
            semantics.set_labelled_by_targets([missing, kept, removed]);
            semantics.set_described_by_targets([kept, missing, removed]);
        }),
    );
    let mut bridge = active_bridge();
    let initial = window_update(&mut bridge, &tree, root);
    let field_id = bridge.published_id(field).unwrap();
    let kept_id = bridge.published_id(kept).unwrap();
    let removed_id = bridge.published_id(removed).unwrap();
    assert_eq!(
        node(&initial, field_id).labelled_by(),
        [kept_id, removed_id]
    );
    assert_eq!(
        node(&initial, field_id).described_by(),
        [kept_id, removed_id]
    );

    assert!(tree.remove_subtree(removed));
    let update = window_update(&mut bridge, &tree, root);
    assert_eq!(node(&update, field_id).labelled_by(), [kept_id]);
    assert_eq!(node(&update, field_id).described_by(), [kept_id]);
}

#[test]
fn inline_boxes_never_publish_replacement_characters() {
    use std::sync::Arc;

    use fret_core::text::{InlineBox, RichText};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let rich = Arc::new(RichText {
        text: "Open \u{fffc}settings".into(),
        inline_boxes: vec![InlineBox {
            id: 1,
            index: 5,
            width: 12.0,
            height: 12.0,
            baseline: None,
            vertical_align: Default::default(),
        }],
        ..Default::default()
    });
    let label = tree
        .spawn_child(
            root,
            NodeKind::RichText(Arc::clone(&rich)),
            NodeStyle::default(),
        )
        .unwrap();
    let button = tree
        .spawn_child(root, NodeKind::RichText(rich), NodeStyle::default())
        .unwrap();
    set_semantics(&mut tree, button, SemanticsNode::new(SemanticsRole::Button));

    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut text, 1.0));
    let mut bridge = active_bridge();
    let [update]: [_; 1] = bridge
        .update(&tree, root, &mut text, WINDOW)
        .try_into()
        .unwrap();
    assert_eq!(
        node(&update, bridge.published_id(label).unwrap()).value(),
        Some("Open settings")
    );
    assert_eq!(
        node(&update, bridge.published_id(button).unwrap()).label(),
        Some("Open settings")
    );
    assert!(
        update
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::TextRun)
    );
    for (_, published) in &update.nodes {
        assert!(!published.label().unwrap_or_default().contains('\u{fffc}'));
        assert!(!published.value().unwrap_or_default().contains('\u{fffc}'));
    }
}

#[test]
fn authored_roles_project_to_their_accesskit_roles() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let roles = [
        ("menubar", Role::MenuBar),
        ("menuitemradio", Role::MenuItemRadio),
        ("toolbar", Role::Toolbar),
        ("meter", Role::Meter),
        ("tooltip", Role::Tooltip),
        ("heading", Role::Heading),
        ("link", Role::Link),
        ("list", Role::List),
        ("listitem", Role::ListItem),
        ("grid", Role::Grid),
        ("gridcell", Role::GridCell),
        ("navigation", Role::Navigation),
        ("main", Role::Main),
        ("region", Role::Region),
        ("form", Role::Form),
    ];
    let expected = roles.map(|(name, role)| {
        let id = add_box(&mut tree, root);
        set_semantics(
            &mut tree,
            id,
            SemanticsNode::new(SemanticsRole::from_name(name).unwrap()),
        );
        (id, role)
    });
    let mut bridge = active_bridge();
    let initial = window_update(&mut bridge, &tree, root);
    for (id, role) in expected {
        assert_eq!(
            node(&initial, bridge.published_id(id).unwrap()).role(),
            role
        );
    }
}

#[test]
fn properties_project_and_controller_overrides_preserve_editable_text() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let meter = add_box(&mut tree, root);
    let error = add_box(&mut tree, root);
    let column = add_box(&mut tree, root);
    let link = add_box(&mut tree, root);
    let input = tree
        .spawn_child(
            root,
            NodeKind::Text("Editable".into()),
            NodeStyle::default(),
        )
        .unwrap();
    tree.set_text_input(input, Some(Default::default()));

    let numeric = SemanticsNumeric {
        value: 60.0,
        min: 0.0,
        max: 100.0,
        step: 1.0,
    };
    set_semantics(
        &mut tree,
        meter,
        SemanticsNode::new(SemanticsRole::Meter).with(|semantics| {
            semantics.numeric = Some(numeric);
            semantics.value = Some("60 percent".into());
            let properties = semantics.properties_mut();
            properties.valuetext = Some("3 out of 5".into());
            properties.busy = Some(true);
        }),
    );
    set_semantics(
        &mut tree,
        input,
        SemanticsNode::new(SemanticsRole::TextInput).with(|semantics| {
            semantics.flags = F::INVALID;
            let properties = semantics.properties_mut();
            properties.error_message = Some(error);
            properties.required = Some(true);
            properties.valuetext = Some("Range description".into());
        }),
    );
    set_semantics(
        &mut tree,
        column,
        SemanticsNode::new(SemanticsRole::ColumnHeader).with(|semantics| {
            semantics.properties_mut().sort_direction = Some(SortDirection::Descending);
        }),
    );
    set_semantics(
        &mut tree,
        link,
        SemanticsNode::new(SemanticsRole::Link).with(|semantics| {
            let properties = semantics.properties_mut();
            properties.keyshortcuts = Some("Control+G".into());
            properties.current = Some(AriaCurrent::Page);
        }),
    );

    let mut bridge = active_bridge();
    let initial = window_update(&mut bridge, &tree, root);
    let range = node(&initial, bridge.published_id(meter).unwrap());
    assert_eq!(range.value(), Some("3 out of 5"));
    assert_eq!(range.numeric_value(), Some(numeric.value));
    assert!(range.is_busy());
    let editor = node(&initial, bridge.published_id(input).unwrap());
    assert_eq!(editor.value(), Some("Editable"));
    assert_eq!(editor.invalid(), Some(accesskit::Invalid::True));
    assert_eq!(
        editor.error_message(),
        Some(bridge.published_id(error).unwrap())
    );
    assert!(editor.is_required());
    assert_eq!(
        node(&initial, bridge.published_id(column).unwrap()).sort_direction(),
        Some(accesskit::SortDirection::Descending)
    );
    let link_node = node(&initial, bridge.published_id(link).unwrap());
    assert_eq!(link_node.keyboard_shortcut(), Some("Control+G"));
    assert_eq!(link_node.aria_current(), Some(accesskit::AriaCurrent::Page));

    let mut managed = ControlSemantics {
        role: SemanticsRole::Meter,
        numeric: Some(numeric),
        ..Default::default()
    };
    managed.properties_mut().valuetext = Some("60 of 100".into());
    managed.properties_mut().busy = Some(false);
    tree.set_control_semantics(meter, Some(managed));
    let delta = window_update(&mut bridge, &tree, root);
    assert_eq!(delta.nodes.len(), 1);
    let range = node(&delta, bridge.published_id(meter).unwrap());
    assert_eq!(range.value(), Some("60 of 100"));
    assert!(!range.is_busy());
}

#[test]
fn error_message_links_follow_surface_privacy_identity_and_removal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let control = add_box(&mut tree, root);
    let error = add_box(&mut tree, root);
    let mut bridge = active_bridge();
    set_semantics(
        &mut tree,
        control,
        SemanticsNode::new(SemanticsRole::TextInput).with(|semantics| {
            semantics.flags = F::INVALID;
            let properties = semantics.properties_mut();
            properties.error_message = Some(error);
            properties.keyshortcuts = Some("Control+F".into());
        }),
    );
    let check = |bridge: &mut Accessibility, tree: &UiTree, linked: bool| {
        let delta = window_update(bridge, tree, root);
        assert_eq!(
            node(&delta, bridge.published_id(control).unwrap()).error_message(),
            linked.then(|| bridge.published_id(error).unwrap())
        );
    };
    check(&mut bridge, &tree, true);
    let previous = bridge.published_id(error).unwrap();

    set_semantics(
        &mut tree,
        error,
        SemanticsNode::default().with(|semantics| semantics.flags = F::SECRET),
    );
    check(&mut bridge, &tree, false);
    tree.node_mut(error).unwrap().set_semantics(None).unwrap();
    check(&mut bridge, &tree, true);
    assert_eq!(bridge.published_id(error), Some(previous));

    tree.append_child(other, error).unwrap();
    check(&mut bridge, &tree, false);
    assert!(bridge.published_id(error).is_none());
    tree.append_child(root, error).unwrap();
    check(&mut bridge, &tree, true);
    let reopened = bridge.published_id(error).unwrap();
    assert_ne!(reopened, previous);
    tree.rotate_semantic_ids(error);
    check(&mut bridge, &tree, true);
    let rotated = bridge.published_id(error).unwrap();
    assert_ne!(rotated, reopened);

    set_semantics(
        &mut tree,
        root,
        SemanticsNode::default().with(|semantics| semantics.flags = F::SECRET),
    );
    let delta = window_update(&mut bridge, &tree, root);
    let private = node(&delta, bridge.published_id(control).unwrap());
    assert_eq!(private.role(), Role::PasswordInput);
    assert!(private.error_message().is_none() && private.keyboard_shortcut().is_none());
    tree.node_mut(root).unwrap().set_semantics(None).unwrap();
    check(&mut bridge, &tree, true);
    assert_eq!(bridge.published_id(error), Some(rotated));
    assert!(tree.remove_subtree(error));
    check(&mut bridge, &tree, false);
}

#[test]
fn private_editor_tracks_merged_error_message_while_the_target_is_private() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("password".into()),
            NodeStyle::default(),
        )
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    let authored = add_box(&mut tree, root);
    let controlled = add_box(&mut tree, root);
    let error = add_box(&mut tree, root);
    set_semantics(
        &mut tree,
        editor,
        SemanticsNode::new(SemanticsRole::TextInput).with(|semantics| {
            semantics.flags = F::SECRET;
            semantics.properties_mut().error_message = Some(authored);
        }),
    );
    let mut control = ControlSemantics {
        role: SemanticsRole::TextInput,
        ..Default::default()
    };
    control.properties_mut().error_message = Some(controlled);
    tree.set_control_semantics(editor, Some(control));
    let mut feedback = ControlSemantics::default();
    feedback.properties_mut().error_message = Some(error);
    tree.set_control_semantic_feedback(editor, Some(feedback));
    let set_flags = |tree: &mut UiTree, target, flags| {
        set_semantics(
            tree,
            target,
            SemanticsNode::default().with(|semantics| semantics.flags = flags),
        );
    };
    set_flags(&mut tree, error, F::SECRET);
    let mut bridge = active_bridge();
    let check = |bridge: &mut Accessibility, tree: &UiTree, expected: Option<NodeId>| {
        let delta = window_update(bridge, tree, root);
        let password = node(&delta, bridge.published_id(editor).unwrap());
        assert_eq!(password.role(), Role::PasswordInput);
        assert_eq!(password.value(), None);
        assert!(!password.supports_action(Action::ReplaceSelectedText));
        assert_eq!(
            password.error_message(),
            expected.map(|target| bridge.published_id(target).unwrap())
        );
    };

    check(&mut bridge, &tree, None);
    set_flags(&mut tree, error, F::empty());
    check(&mut bridge, &tree, Some(error));
    for flags in [F::SECRET, F::HIDDEN, F::AGENT_HIDDEN] {
        set_flags(&mut tree, error, flags);
        check(&mut bridge, &tree, None);
        set_flags(&mut tree, error, F::empty());
        check(&mut bridge, &tree, Some(error));
    }
    tree.set_control_semantic_feedback(editor, None);
    check(&mut bridge, &tree, Some(controlled));
    set_flags(&mut tree, controlled, F::SECRET);
    check(&mut bridge, &tree, None);
    set_flags(&mut tree, controlled, F::empty());
    check(&mut bridge, &tree, Some(controlled));
    tree.set_control_semantics(editor, None);
    check(&mut bridge, &tree, Some(authored));
    set_flags(&mut tree, authored, F::SECRET);
    check(&mut bridge, &tree, None);
    set_flags(&mut tree, authored, F::empty());
    check(&mut bridge, &tree, Some(authored));
}

#[derive(Default)]
struct Announced(Vec<(String, Live)>);

impl TreeChangeHandler for Announced {
    fn node_added(&mut self, node: &NodeRef) {
        if node.live() != Live::Off
            && let Some(label) = node.label()
        {
            self.0.push((label, node.live()));
        }
    }
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[test]
fn announcements_are_incremental_repeated_and_independent_per_surface_and_consumer() {
    let mut tree = UiTree::new();
    let left = tree.spawn(NodeKind::Box, NodeStyle::default());
    let right = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut bridge = active_bridge();
    let mut second_reader = active_bridge();
    let mut right_reader = active_bridge();
    tree.announce(left, "Before subscription", LiveRegion::Polite);
    let initial = window_update(&mut bridge, &tree, left);
    assert_eq!(
        node(&initial, ROOT).children(),
        &[bridge.published_id(left).unwrap()]
    );
    let mut consumer = Tree::new(initial, true);
    let _ = window_update(&mut second_reader, &tree, left);
    let _ = window_update(&mut right_reader, &tree, right);

    tree.announce(left, "Saved", LiveRegion::Polite);
    tree.announce(left, "Saved", LiveRegion::Polite);
    tree.announce(left, "Upload failed", LiveRegion::Assertive);
    tree.clear_dirty();
    let mut text = TextLayoutCache::new();
    assert!(
        right_reader
            .update(&tree, right, &mut text, WINDOW)
            .is_empty()
    );
    let mut late_reader = active_bridge();
    let late = window_update(&mut late_reader, &tree, left);
    assert_eq!(
        node(&late, ROOT).children(),
        &[late_reader.published_id(left).unwrap()]
    );

    let delta = window_update(&mut bridge, &tree, left);
    assert_eq!(delta.nodes.len(), 4);
    assert!(delta.tree.is_none());
    let &[surface, first, repeat, last] = node(&delta, ROOT).children() else {
        panic!("expected the surface and three announcement nodes");
    };
    assert_eq!(surface, bridge.published_id(left).unwrap());
    assert_ne!(first, repeat);
    for (id, role, label, priority) in [
        (first, Role::Status, "Saved", Live::Polite),
        (repeat, Role::Status, "Saved", Live::Polite),
        (last, Role::Alert, "Upload failed", Live::Assertive),
    ] {
        assert_ne!(id.0 & SYNTHETIC_BIT, 0);
        let message = node(&delta, id);
        assert_eq!(
            (message.role(), message.label(), message.live()),
            (role, Some(label), Some(priority))
        );
        assert!(message.is_live_atomic());
    }
    let mut announced = Announced::default();
    consumer.update_and_process_changes(delta, &mut announced);
    assert_eq!(announced.0.len(), 3);
    assert_eq!(
        announced
            .0
            .iter()
            .filter(|(message, _)| message == "Saved")
            .count(),
        2
    );
    let independent = window_update(&mut second_reader, &tree, left);
    assert_eq!(node(&independent, ROOT).children().len(), 4);

    let cleanup = window_update(&mut bridge, &tree, left);
    assert_eq!(cleanup.nodes.len(), 1);
    consumer.update_and_process_changes(cleanup, &mut announced);
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(first, TreeId::ROOT)
            .is_none()
    );
    assert_eq!(announced.0.len(), 3);
    assert!(bridge.update(&tree, left, &mut text, WINDOW).is_empty());
}

#[test]
fn virtual_status_updates_keep_the_first_announcement_deadline() {
    use super::A11yFrame;
    use std::time::Duration;

    for (priority, interval) in [(LiveRegion::Polite, 1000), (LiveRegion::Assertive, 400)] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let row = add_box(&mut tree, root);
        let label = |tree: &mut UiTree, step| {
            set_semantics(
                tree,
                row,
                SemanticsNode::new(SemanticsRole::Status).with(|semantics| {
                    semantics.label = Some(format!("Progress {step}").into());
                    semantics.live = Some(priority);
                }),
            );
        };
        label(&mut tree, 0);
        let mut bridge = active_bridge();
        stage_live_rows(&mut bridge, &tree, root, &[row], 0..1);
        let mut text = TextLayoutCache::new();
        let mut publish = |tree: &UiTree, ms| {
            bridge
                .update_with_dt(
                    tree,
                    root,
                    &mut text,
                    WINDOW,
                    A11yFrame {
                        dt: Duration::from_millis(ms),
                        ..Default::default()
                    },
                )
                .into_iter()
                .flat_map(|update| update.nodes)
                .filter_map(|(_, node)| {
                    node.live().filter(|&live| live != Live::Off)?;
                    node.label().map(str::to_owned)
                })
                .collect::<Vec<_>>()
        };
        assert!(publish(&tree, 0).is_empty());
        for step in 1..=5 {
            label(&mut tree, step);
            let messages = publish(&tree, if step == 1 { 0 } else { interval / 4 });
            if step < 5 {
                assert!(messages.is_empty());
            } else {
                assert_eq!(messages, ["Progress 5"]);
            }
        }
    }
}

#[test]
fn realized_plain_virtual_rows_block_inherited_live_announcements() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let row = add_box(&mut tree, root);
    set_semantics(
        &mut tree,
        root,
        SemanticsNode::new(SemanticsRole::Status).with(|semantics| {
            semantics.live = Some(LiveRegion::Polite);
        }),
    );
    let mut bridge = active_bridge();
    let mut check_row = |tree: &mut UiTree, label: &str| {
        set_semantics(
            tree,
            row,
            SemanticsNode::new(SemanticsRole::Row).with(|semantics| {
                semantics.label = Some(label.into());
            }),
        );
        bridge.set_virtual_viewport(
            tree,
            super::VirtualViewport {
                container: root,
                total_count: 1,
                visible: 0..1,
                fixed_nodes: &[],
                a11y_focused_item: None,
            },
            |_| {
                Some(super::VirtualItem {
                    key: label.into(),
                    node: Some(row),
                })
            },
        );
        let update = window_update(&mut bridge, tree, root);
        let access = bridge.published_id(row).unwrap();
        assert_eq!(node(&update, access).live(), Some(Live::Off));
        access
    };
    let first = check_row(&mut tree, "First");
    tree.retire_occupant(row).unwrap();
    assert_ne!(check_row(&mut tree, "Second"), first);
}

#[test]
fn revealing_an_overscan_row_refreshes_nested_live_descendants() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [first, row] = [add_box(&mut tree, root), add_box(&mut tree, root)];
    let middle = add_box(&mut tree, row);
    let status = add_box(&mut tree, middle);
    let set_status = |tree: &mut UiTree, label: &str| {
        set_semantics(
            tree,
            status,
            SemanticsNode::new(SemanticsRole::Status).with(|semantics| {
                semantics.label = Some(label.into());
                semantics.live = Some(LiveRegion::Polite);
            }),
        );
    };
    set_status(&mut tree, "Queued");
    let mut bridge = active_bridge();
    stage_live_rows(&mut bridge, &tree, root, &[first, row], 0..1);
    let _ = window_update(&mut bridge, &tree, root);
    assert!(bridge.published_id(status).is_some());
    stage_live_rows(&mut bridge, &tree, root, &[first, row], 1..2);
    let reveal = window_update(&mut bridge, &tree, root);
    assert!(
        !reveal
            .nodes
            .iter()
            .any(|(_, node)| node.live() == Some(Live::Polite))
    );
    set_status(&mut tree, "Running");
    let change = window_update(&mut bridge, &tree, root);
    assert!(
        change
            .nodes
            .iter()
            .any(|(_, node)| node.live() == Some(Live::Polite) && node.label() == Some("Running"))
    );
}

fn stage_live_rows(
    bridge: &mut Accessibility,
    tree: &UiTree,
    root: NodeId,
    rows: &[NodeId],
    visible: std::ops::Range<usize>,
) {
    bridge.set_virtual_viewport(
        tree,
        super::VirtualViewport {
            container: root,
            total_count: rows.len(),
            visible,
            fixed_nodes: &[],
            a11y_focused_item: None,
        },
        |index| {
            Some(super::VirtualItem {
                key: index.to_string().into(),
                node: Some(rows[index]),
            })
        },
    );
}

#[test]
fn announcements_survive_structural_lag_and_expire_on_reset_or_surface_removal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = add_box(&mut tree, root);
    let mut bridge = active_bridge();
    let _ = window_update(&mut bridge, &tree, root);
    tree.announce(root, "After rebuild", LiveRegion::Assertive);
    for _ in 0..5_000 {
        tree.mark_dirty(child, DirtyFlags::A11Y);
    }
    let rebuilt = window_update(&mut bridge, &tree, root);
    assert!(
        rebuilt
            .nodes
            .iter()
            .any(|(id, _)| *id == bridge.published_id(child).unwrap())
    );
    assert!(
        rebuilt
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("After rebuild"))
    );

    tree.announce(root, "Before reset", LiveRegion::Polite);
    bridge.reset();
    let restarted = window_update(&mut bridge, &tree, root);
    assert_eq!(
        node(&restarted, ROOT).children(),
        &[bridge.published_id(root).unwrap()]
    );

    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.announce(root, "Before switching", LiveRegion::Polite);
    let switched = window_update(&mut bridge, &tree, other);
    assert_eq!(
        node(&switched, ROOT).children(),
        &[bridge.published_id(other).unwrap()]
    );
    let switched_back = window_update(&mut bridge, &tree, root);
    assert_eq!(
        node(&switched_back, ROOT).children(),
        &[bridge.published_id(root).unwrap()]
    );
    tree.announce(root, "Before removal", LiveRegion::Polite);
    assert!(tree.remove_subtree(root));
    let removed = window_update(&mut bridge, &tree, root);
    assert!(node(&removed, ROOT).children().is_empty());
}

#[test]
fn graft_rebuild_retries_unaccepted_announcements() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut bridge = active_bridge();
    let mut text = TextLayoutCache::new();
    let target = GraftTarget {
        tree_id: TreeId(Uuid::from_u128(1)),
        scale: 1.0,
    };
    let [native, graft, focus]: [TreeUpdate; 3] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(native, true);
    let mut announced = Announced::default();
    for update in [graft, focus] {
        consumer.update_and_process_changes(update, &mut announced);
    }

    tree.announce(root, "Saved", LiveRegion::Polite);
    bridge.update_if_active(&tree, root, &mut text, target, |_| {});
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    let mut calls = 0;
    bridge.update_if_active(&tree, root, &mut text, target, |produce| {
        calls += 1;
        if calls == 1 {
            let native = produce();
            assert_eq!(native.tree_id, TreeId::ROOT);
            consumer.update_and_process_changes(native, &mut announced);
        }
    });
    assert_eq!(calls, 2);
    assert!(announced.0.is_empty());
    bridge.update_if_active(&tree, root, &mut text, target, |produce| {
        consumer.update_and_process_changes(produce(), &mut announced);
    });
    assert_eq!(announced.0, [("Saved".to_owned(), Live::Polite)]);
}

#[test]
fn projects_reveal_clips_and_scroll_from_retained_style_flags() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let viewport = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(40.0);
                style.height = Length::Px(30.0);
                style.flex_shrink = 0.0;
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
                style.grid_template_columns = vec![GridTrack::fr(1.0); 64];
            }),
        )
        .unwrap();
    let content = tree
        .spawn_child(
            viewport,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(80.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let reveal = add_box(&mut tree, root);
    tree.node_mut(reveal)
        .unwrap()
        .edit_style(|style| style.reveal_height = Some(0.5))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 120.0])));

    let mut bridge = active_bridge();
    let initial = window_update(&mut bridge, &tree, root);
    assert!(!node(&initial, bridge.published_id(root).unwrap()).clips_children());
    let reveal = node(&initial, bridge.published_id(reveal).unwrap());
    assert!(reveal.clips_children() && reveal.scroll_y().is_none());
    let viewport_id = bridge.published_id(viewport).unwrap();
    let scroll = node(&initial, viewport_id);
    assert!(scroll.clips_children() && scroll.supports_action(Action::ScrollDown));
    assert_eq!(scroll.scroll_y_max(), Some(50.0));
    assert!(tree.set_scroll_offset(viewport, [0.0, 12.0]));
    let delta = window_update(&mut bridge, &tree, root);
    assert_eq!(node(&delta, viewport_id).scroll_y(), Some(12.0));
    assert!(
        !delta
            .nodes
            .iter()
            .any(|(id, _)| *id == bridge.published_id(content).unwrap())
    );

    tree.node_mut(viewport)
        .unwrap()
        .edit_style(|style| style.scroll_mode = ScrollMode::Never)
        .unwrap();
    let delta = window_update(&mut bridge, &tree, root);
    let clipped = node(&delta, viewport_id);
    assert!(clipped.clips_children());
    assert!(clipped.scroll_y().is_none() && !clipped.supports_action(Action::ScrollDown));
}
