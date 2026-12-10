use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler, common_filter};
use fret_a11y::accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Point, Role, ScrollHint,
    ScrollUnit, Toggled, TreeId, TreeUpdate, Uuid,
};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_core::{
    ActionId, ChangeSource, EventKind, InputEvent, NodeId, NodeKind, NodeStyle, UiAction, UiTree,
    behaviors::{Layer, LayerKind, Tooltip},
    layout::{Display, LayoutDirection, LayoutPass, Length, Overflow, Position, ViewportMetrics},
    semantics::{
        A11yChange, ControlSemantics, HasPopup, LiveRegion, Orientation, SemanticsActions as A,
        SemanticsFlags as F, SemanticsNode, SemanticsRole as R,
    },
    text::TextLayoutCache,
};
use fret_render::{Icon, IconPath, IconStyle, Rect};

const ROOT: AccessId = AccessId(0);

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

struct Projection {
    bridge: Accessibility,
    text: TextLayoutCache,
    target: GraftTarget,
}

impl Projection {
    fn new(tree_id: TreeId) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        Self {
            bridge,
            text: TextLayoutCache::new(),
            target: GraftTarget {
                tree_id,
                scale: 2.0,
            },
        }
    }

    fn updates(&mut self, tree: &mut UiTree, root: NodeId) -> Vec<TreeUpdate> {
        self.bridge.update(tree, root, &mut self.text, self.target)
    }

    fn update(&mut self, tree: &mut UiTree, root: NodeId) -> TreeUpdate {
        let [update]: [_; 1] = self.updates(tree, root).try_into().unwrap();
        update
    }

    fn id(&self, id: NodeId) -> AccessId {
        self.bridge.published_id(id).unwrap()
    }

    fn published<'a>(&self, consumer: &'a Tree, id: NodeId) -> Option<NodeRef<'a>> {
        consumer
            .state()
            .node_by_tree_local_id(self.bridge.published_id(id)?, self.target.tree_id)
    }

    fn act(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        action: Action,
        data: Option<ActionData>,
    ) -> ActionResult {
        self.bridge.action(
            tree,
            ActionRequest {
                action,
                data,
                target_tree: self.target.tree_id,
                target_node: self.bridge.published_id(id).unwrap_or(AccessId(u64::MAX)),
            },
        )
    }
}

fn node(update: &TreeUpdate, id: AccessId) -> &Node {
    &update.nodes.iter().find(|(key, _)| *key == id).unwrap().1
}

fn box_node(tree: &mut UiTree, parent: Option<NodeId>) -> NodeId {
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    node
}

fn replay(consumer: &mut Tree, update: TreeUpdate) {
    let (id, tree_id) = (update.focus, update.tree_id);
    consumer.update_and_process_changes(update, &mut IgnoreChanges);
    let state = consumer.state();
    let mut node = state.node_by_tree_local_id(id, tree_id).unwrap();
    let mut path = std::collections::HashSet::new();
    while let Some(parent) = node.parent() {
        assert!(path.insert(node.id()), "cyclic focus ancestry");
        assert!(parent.child_ids().any(|child| child == node.id()));
        node = parent;
    }
    assert_eq!(node.id(), state.root_id());
}

fn request(consumer: &Tree, id: AccessId, action: Action) -> ActionRequest {
    let node = consumer
        .state()
        .node_by_tree_local_id(id, TreeId::ROOT)
        .unwrap();
    assert!(node.data().supports_action(action));
    let (target_node, target_tree) = node.locate();
    ActionRequest {
        action,
        target_node,
        target_tree,
        data: None,
    }
}

#[test]
fn native_root_revokes_actions_when_the_source_tree_changes_or_the_bridge_resets() {
    let make_tree = |action| {
        let mut tree = UiTree::new();
        let root = box_node(&mut tree, None);
        let button = box_node(&mut tree, Some(root));
        tree.set_click_action(button, Some(ActionId(action)));
        (tree, root, button)
    };
    let (mut first, root, button) = make_tree(1);
    let (mut second, next_root, next_button) = make_tree(2);
    assert_eq!((root, button), (next_root, next_button));
    assert_eq!(first.semantics_id(button), second.semantics_id(button));

    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut first, root), true);
    let original = request(&consumer, projection.id(button), Action::Click);
    assert!(matches!(
        projection.bridge.action(&mut first, original.clone()),
        ActionResult::Widget(action) if action.target == button
    ));
    assert_eq!(
        projection.bridge.action(&mut second, original.clone()),
        ActionResult::Ignored
    );

    replay(&mut consumer, projection.update(&mut second, next_root));
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(original.target_node, TreeId::ROOT)
            .is_none()
    );
    assert_eq!(
        projection.bridge.action(&mut second, original),
        ActionResult::Ignored
    );
    let swapped = request(&consumer, projection.id(next_button), Action::Click);
    assert!(matches!(
        projection.bridge.action(&mut second, swapped.clone()),
        ActionResult::Widget(action) if action.target == next_button
    ));

    projection.bridge.reset();
    assert_eq!(
        projection.bridge.action(&mut second, swapped.clone()),
        ActionResult::Ignored
    );
    replay(&mut consumer, projection.update(&mut second, next_root));
    assert_eq!(
        projection.bridge.action(&mut second, swapped.clone()),
        ActionResult::Ignored
    );
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(swapped.target_node, TreeId::ROOT)
            .is_none()
    );
    let fresh = request(&consumer, projection.id(next_button), Action::Click);
    assert!(matches!(
        projection.bridge.action(&mut second, fresh),
        ActionResult::Widget(action) if action.target == next_button
    ));
}

#[test]
fn reopening_a_retained_dialog_revokes_actions_from_the_previous_opening() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let dialog = box_node(&mut tree, None);
    let button = box_node(&mut tree, Some(dialog));
    tree.set_click_action(button, Some(ActionId(1)));
    let layer = Layer::new(dialog, LayerKind::Modal);
    tree.open_layer(root, layer).unwrap();

    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let dialog_id = projection.id(dialog);
    let stale = request(&consumer, projection.id(button), Action::Click);
    let occupant = tree.occupant_id(button).unwrap();
    let opening = tree.layer_open_generation(dialog).unwrap();

    tree.set_click_action(button, Some(ActionId(2)));
    for update in projection.updates(&mut tree, root) {
        replay(&mut consumer, update);
    }
    assert_eq!(projection.id(button), stale.target_node);
    assert!(matches!(
        projection.bridge.action(&mut tree, stale.clone()),
        ActionResult::Widget(action) if action.target == button
    ));

    assert!(tree.close_layer(dialog));
    assert_eq!(
        projection.bridge.action(&mut tree, stale.clone()),
        ActionResult::Ignored
    );
    tree.open_layer(root, layer).unwrap();
    assert!(occupant.is_live_in(&tree));
    assert_ne!(tree.layer_open_generation(dialog), Some(opening));
    assert_eq!(
        projection.bridge.action(&mut tree, stale.clone()),
        ActionResult::Ignored
    );

    replay(&mut consumer, projection.update(&mut tree, root));
    for old in [dialog_id, stale.target_node] {
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(old, TreeId::ROOT)
                .is_none()
        );
    }
    assert_eq!(
        projection.bridge.action(&mut tree, stale),
        ActionResult::Ignored
    );
    let fresh = request(&consumer, projection.id(button), Action::Click);
    assert!(matches!(
        projection.bridge.action(&mut tree, fresh),
        ActionResult::Widget(action) if action.target == button
    ));
}

#[test]
fn focus_moves_between_nested_projections_without_changing_the_focused_node() {
    let mut tree = UiTree::new();
    let outer = box_node(&mut tree, None);
    let inner = box_node(&mut tree, Some(outer));
    let target = tree
        .spawn_child(
            inner,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();

    assert!(tree.set_focus_in(outer, target));
    let mut outer_projection = Projection::new(TreeId::ROOT);
    let mut inner_projection = Projection::new(TreeId::ROOT);
    let mut outer_consumer = Tree::new(outer_projection.update(&mut tree, outer), true);
    let mut inner_consumer = Tree::new(inner_projection.update(&mut tree, inner), true);
    let focus = |consumer: &Tree| consumer.state().focus().unwrap().locate().0;
    assert_eq!(focus(&outer_consumer), outer_projection.id(target));
    assert_eq!(focus(&inner_consumer), ROOT);

    for surface in [inner, outer] {
        assert!(tree.set_focus_in(surface, target));
        assert_eq!(tree.focused(), Some(target));
        let outer_update = outer_projection.update(&mut tree, outer);
        let inner_update = inner_projection.update(&mut tree, inner);
        assert!(outer_update.nodes.is_empty() && inner_update.nodes.is_empty());
        replay(&mut outer_consumer, outer_update);
        replay(&mut inner_consumer, inner_update);
        let mut expected = [ROOT, ROOT];
        expected[usize::from(surface == inner)] = if surface == inner {
            inner_projection.id(target)
        } else {
            outer_projection.id(target)
        };
        assert_eq!([focus(&outer_consumer), focus(&inner_consumer)], expected);
    }
}

#[test]
fn projected_focus_falls_back_through_eligible_containers_before_emission() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let group = box_node(&mut tree, Some(root));
    let target = tree
        .spawn_child(
            group,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    assert!(tree.set_focus_in(root, target));
    let tree_id = TreeId(Uuid::from_u128(1));
    let mut projection = Projection::new(tree_id);
    let [window, subtree, focus]: [_; 3] = projection.updates(&mut tree, root).try_into().unwrap();
    let graft = node(&window, ROOT).children()[0];
    assert_eq!(node(&window, graft).tree_id(), Some(tree_id));
    assert_eq!((window.tree_id, window.focus), (TreeId::ROOT, ROOT));
    assert_eq!(
        (subtree.tree_id, subtree.focus),
        (tree_id, projection.id(target))
    );
    assert_eq!((focus.tree_id, focus.focus), (TreeId::ROOT, graft));
    let mut consumer = Tree::new(window, true);
    replay(&mut consumer, subtree);
    assert_eq!(
        consumer.state().focus().unwrap().locate(),
        (ROOT, TreeId::ROOT)
    );
    replay(&mut consumer, focus);
    assert_eq!(
        consumer.state().focus().unwrap().locate(),
        (projection.id(target), tree_id)
    );

    for (disabled, expected) in [
        (target, projection.id(target)),
        (group, projection.id(root)),
        (root, ROOT),
    ] {
        tree.set_control_semantics(
            disabled,
            Some(ControlSemantics {
                aria_disabled: true,
                ..Default::default()
            }),
        );
        assert_eq!(tree.focused(), Some(target));
        let update = projection.update(&mut tree, root);
        assert_eq!((update.tree_id, update.focus), (tree_id, expected));
        replay(&mut consumer, update);
        assert_eq!(
            consumer.state().focus().unwrap().locate(),
            (expected, tree_id)
        );
        assert!(projection.updates(&mut tree, root).is_empty());

        tree.set_control_semantics(disabled, None);
        replay(&mut consumer, projection.update(&mut tree, root));
        assert_eq!(
            consumer.state().focus().unwrap().locate(),
            (projection.id(target), tree_id)
        );
    }
}

#[test]
fn attaching_a_layer_to_the_projection_dirties_its_authored_parent() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let group = box_node(&mut tree, Some(root));
    let popup = box_node(&mut tree, Some(group));
    let target = tree
        .spawn_child(
            popup,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    assert!(tree.set_focus_in(root, target));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let mut stream = tree.subscribe_a11y();

    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    assert!(
        stream
            .pull(&tree)
            .unwrap()
            .any(|change| change == (group, A11yChange::Full))
    );
    let delta = projection.update(&mut tree, root);
    assert_eq!(delta.focus, projection.id(target));
    assert!(node(&delta, projection.id(group)).children().is_empty());
    assert_eq!(
        node(&delta, ROOT).children(),
        [root, popup].map(|id| projection.id(id))
    );
    replay(&mut consumer, delta);
}

#[test]
fn incremental_consumer_retires_nodes_and_reaches_focus_after_a_removal_storm() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let removed = box_node(&mut tree, Some(root));
    let survivors = box_node(&mut tree, Some(root));
    let focusable = NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All);
    let old_focus = tree
        .spawn_child(removed, NodeKind::Box, focusable.clone())
        .unwrap();
    let focus_after_storm = tree
        .spawn_child(survivors, NodeKind::Box, focusable)
        .unwrap();
    let mut storm = vec![old_focus];
    storm.extend((0..4096).map(|_| box_node(&mut tree, Some(removed))));
    let moved = box_node(&mut tree, Some(removed));
    assert!(tree.set_focus_in(root, old_focus));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let retired: Vec<_> = storm.iter().map(|&id| projection.id(id)).collect();
    let mut stream = tree.subscribe_a11y();

    tree.append_child(survivors, moved).unwrap();
    tree.reorder_children(survivors, &[moved, focus_after_storm])
        .unwrap();
    let dirty: Vec<_> = stream.pull(&tree).unwrap().collect();
    for parent in [removed, survivors] {
        assert!(dirty.contains(&(parent, A11yChange::Full)));
    }
    let delta = projection.update(&mut tree, root);
    assert!(delta.tree.is_none());
    assert_eq!(
        node(&delta, projection.id(survivors)).children(),
        [moved, focus_after_storm].map(|id| projection.id(id))
    );
    replay(&mut consumer, delta);

    assert_eq!(tree.remove_children(removed), Ok(storm.len()));
    assert!(stream.pull(&tree).is_err());
    assert_eq!(tree.focused(), Some(focus_after_storm));
    let recovery = projection.update(&mut tree, root);
    assert!(recovery.tree.is_none());
    assert_eq!(recovery.focus, projection.id(focus_after_storm));
    replay(&mut consumer, recovery);
    let lookup = |id| consumer.state().node_by_tree_local_id(id, TreeId::ROOT);
    assert!(retired.into_iter().all(|id| lookup(id).is_none()));
    assert!(
        lookup(projection.id(removed))
            .unwrap()
            .children()
            .next()
            .is_none()
    );
    assert_eq!(
        lookup(projection.id(moved))
            .unwrap()
            .parent()
            .unwrap()
            .locate()
            .0,
        projection.id(survivors)
    );
    assert_eq!(
        consumer.state().focus().unwrap().locate().0,
        projection.id(focus_after_storm)
    );
    assert!(projection.updates(&mut tree, root).is_empty());
}

#[test]
fn accessibility_focus_is_exposed_for_all_and_accessibility_modes() {
    use fret_core::FocusMode;

    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let modes = [
        FocusMode::None,
        FocusMode::Click,
        FocusMode::All,
        FocusMode::Accessibility,
    ];
    let targets = modes.map(|mode| {
        let target = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = mode),
            )
            .unwrap();
        tree.node_mut(target)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(R::Button)))
            .unwrap();
        target
    });
    let mut projection = Projection::new(TreeId::ROOT);
    let first = projection.update(&mut tree, root);
    for (mode, target) in modes.into_iter().zip(targets) {
        let eligible = matches!(mode, FocusMode::All | FocusMode::Accessibility);
        assert_eq!(
            node(&first, projection.id(target)).supports_action(Action::Focus),
            eligible
        );
        assert_eq!(
            projection.act(&mut tree, target, Action::Focus, None),
            if eligible {
                ActionResult::Handled
            } else {
                ActionResult::Ignored
            }
        );
    }
    assert_eq!(tree.focused(), Some(targets[3]));
    assert_eq!(
        projection.update(&mut tree, root).focus,
        projection.id(targets[3])
    );
}

#[test]
fn sticky_offsets_reach_the_accesskit_consumer_on_scroll_without_layout() {
    let mut tree = UiTree::new();
    let fixed = |height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(height);
            style.flex_shrink = 0.0;
        })
    };
    let root = tree.spawn(
        NodeKind::Box,
        fixed(60.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = fret_core::layout::FlexDirection::Column;
        }),
    );
    tree.spawn_child(root, NodeKind::Box, fixed(25.0)).unwrap();
    let header = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(20.0).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Px(3.0);
            }),
        )
        .unwrap();
    tree.node_mut(header)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(R::Button)))
        .unwrap();
    let content = tree.spawn_child(root, NodeKind::Box, fixed(200.0)).unwrap();
    let pass = || LayoutPass::new(ViewportMetrics::new([100.0, 60.0]));
    tree.layout(pass());
    let mut projection = Projection::new(TreeId::ROOT);
    projection.target.scale = 1.0;
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    assert!(tree.set_scroll_offset(root, [0.0, 46.0]));
    assert!(!tree.needs_layout(&pass()));
    let delta = projection.update(&mut tree, root);
    assert!(
        delta
            .nodes
            .iter()
            .any(|(id, _)| *id == projection.id(header))
    );
    assert!(
        delta
            .nodes
            .iter()
            .all(|(id, _)| *id != projection.id(content))
    );
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    let bounds = consumer
        .state()
        .node_by_tree_local_id(projection.id(header), TreeId::ROOT)
        .unwrap()
        .bounding_box()
        .unwrap();
    assert_eq!(
        tree.visual_bounds(header),
        Some(Rect::new(0.0, 3.0, 100.0, 20.0))
    );
    assert_eq!(
        (bounds.x0, bounds.y0, bounds.x1, bounds.y1),
        (0.0, 3.0, 100.0, 23.0)
    );
}

#[test]
fn recycled_row_revokes_consumer_actions_and_replaces_incremental_references() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let row = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.overflow_y = Overflow::Scroll),
        )
        .unwrap();
    let label = tree
        .spawn_child(row, NodeKind::Text("Name".into()), NodeStyle::default())
        .unwrap();
    let editor = tree
        .spawn_child(
            row,
            NodeKind::Text("same value".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    let watcher = box_node(&mut tree, Some(root));
    let unrelated = box_node(&mut tree, Some(root));
    tree.set_text_input(editor, Some(Default::default()));
    assert!(tree.set_focus_in(root, editor));
    for (id, semantics) in [
        (row, SemanticsNode::new(R::Row)),
        (
            editor,
            SemanticsNode::new(R::TextInput).with(|sem| sem.labelled_by = Some(label)),
        ),
        (
            watcher,
            SemanticsNode::new(R::ComboBox).with(|sem| {
                sem.active_descendant = Some(editor);
                sem.described_by = Some(label);
                sem.controls = vec![row];
            }),
        ),
    ] {
        tree.node_mut(id)
            .unwrap()
            .set_semantics(Some(semantics))
            .unwrap();
    }
    let bind_actions = |tree: &mut UiTree, row_action, editor_action| {
        for (node, action) in [(row, row_action), (editor, editor_action)] {
            tree.set_event_actions(node, &[(EventKind::Click, ActionId(action))]);
        }
    };
    bind_actions(&mut tree, 1, 2);
    let mut projection = Projection::new(TreeId::ROOT);
    assert_eq!(
        projection.text.register_font_bytes(ttf_noto_sans::REGULAR),
        1
    );
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([300.0, 100.0])).with_text(&mut projection.text, 1.0),
    );
    let publish = |projection: &mut Projection, tree: &UiTree| {
        let mut updates = Vec::new();
        projection.bridge.update_if_active(
            tree,
            root,
            &mut projection.text,
            projection.target,
            |produce| updates.push(produce()),
        );
        let [update]: [_; 1] = updates.try_into().unwrap();
        update
    };
    let initial = publish(&mut projection, &tree);
    let [old_row, old_label, old_editor] = [row, label, editor].map(|id| projection.id(id));
    let old_scroll = node(&initial, old_row).children()[0];
    let old_content = node(&initial, old_scroll).children()[0];
    let old_selection = *node(&initial, old_editor).text_selection().unwrap();
    let mut consumer = Tree::new(initial, true);
    let stale = [old_row, old_editor].map(|id| request(&consumer, id, Action::Click));
    let reject_stale = |projection: &Projection, tree: &mut UiTree| {
        for action in &stale {
            assert_eq!(
                projection.bridge.action(tree, action.clone()),
                ActionResult::Ignored
            );
        }
        assert!(tree.pending_actions().is_empty());
    };

    tree.retire_occupant(row).unwrap();
    reject_stale(&projection, &mut tree);
    bind_actions(&mut tree, 3, 4);
    reject_stale(&projection, &mut tree);
    let delta = publish(&mut projection, &tree);
    let [new_row, new_label, new_editor] = [row, label, editor].map(|id| projection.id(id));
    assert!(delta.tree.is_none());
    assert_eq!(delta.focus, new_editor);
    assert!(
        !delta
            .nodes
            .iter()
            .any(|(id, _)| *id == projection.id(unrelated) || *id == ROOT)
    );
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    let get = |id| consumer.state().node_by_tree_local_id(id, TreeId::ROOT);
    for old in [
        old_row,
        old_label,
        old_editor,
        old_scroll,
        old_content,
        old_selection.focus.node,
    ] {
        assert!(get(old).is_none());
    }
    assert_eq!(
        get(new_row).unwrap().parent().unwrap().locate().0,
        projection.id(root)
    );
    let editor_projection = get(new_editor).unwrap();
    assert_eq!(editor_projection.data().labelled_by(), [new_label]);
    assert_eq!(editor_projection.label().as_deref(), Some("Name"));
    let selection = editor_projection.data().text_selection().unwrap();
    assert_eq!(
        get(selection.focus.node).unwrap().data().value(),
        Some("same value")
    );
    assert_eq!(
        get(selection.focus.node)
            .unwrap()
            .parent()
            .unwrap()
            .locate()
            .0,
        new_editor
    );
    let watcher_node = get(projection.id(watcher)).unwrap();
    // Recycling the row retires the previous occupant's active-descendant reference while
    // structural relations update incrementally to the replacement IDs.
    assert_eq!(watcher_node.data().active_descendant(), None);
    assert_eq!(watcher_node.data().described_by(), [new_label]);
    assert_eq!(watcher_node.data().controls(), [new_row]);
    assert_eq!(consumer.state().focus().unwrap().locate().0, new_editor);

    // Rebinding active_descendant to the replacement occupant updates incrementally too.
    tree.node_mut(watcher)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(R::ComboBox).with(|sem| {
            sem.active_descendant = Some(editor);
            sem.described_by = Some(label);
            sem.controls = vec![row];
        })))
        .unwrap();
    let rebound_delta = publish(&mut projection, &tree);
    assert!(rebound_delta.tree.is_none());
    assert!(
        !rebound_delta
            .nodes
            .iter()
            .any(|(id, _)| *id == projection.id(unrelated) || *id == ROOT)
    );
    consumer.update_and_process_changes(rebound_delta, &mut IgnoreChanges);
    let get = |id| consumer.state().node_by_tree_local_id(id, TreeId::ROOT);
    assert_eq!(
        get(projection.id(watcher))
            .unwrap()
            .data()
            .active_descendant(),
        Some(new_editor)
    );

    reject_stale(&projection, &mut tree);
    let fresh = request(&consumer, new_editor, Action::Click);
    let ActionResult::Widget(action) = projection.bridge.action(&mut tree, fresh) else {
        panic!("expected the replacement editor's activation");
    };
    assert!(tree.activate_semantic(root, action.target));
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { source, action: ActionId(4), .. }] if *source == editor
        )
    );
    let stale_selection = ActionRequest {
        data: Some(ActionData::SetTextSelection(old_selection)),
        ..request(&consumer, new_editor, Action::SetTextSelection)
    };
    assert_eq!(
        projection.bridge.action(&mut tree, stale_selection),
        ActionResult::Ignored
    );
}

#[test]
fn lifecycle_transitions_keep_input_paint_and_accessibility_in_sync() {
    use fret_core::{
        PointerButton, PointerId, PseudoState,
        input::{PointerCapture, PointerPhase},
        paint::{PaintCache, extract_draw_list},
    };
    use fret_render::{Color, DrawCmd, DrawList};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Transition {
        DisplayNone,
        SemanticHide,
        Disable,
        ReadOnly,
        Reparent,
        Remove,
        Blur,
        Modal,
    }
    use Transition::*;

    let marker = Color::from_linear(0.3, 0.5, 0.7, 1.0);
    let mouse = PointerId::Mouse;
    let point = [5.0, 5.0];
    let size = |style: &mut NodeStyle| {
        style.width = Length::Px(80.0);
        style.height = Length::Px(28.0);
    };
    for transition in [
        DisplayNone,
        SemanticHide,
        Disable,
        ReadOnly,
        Reparent,
        Remove,
        Blur,
        Modal,
    ] {
        let mut tree = UiTree::new();
        let root = box_node(&mut tree, None);
        let destination = box_node(&mut tree, None);
        let parent = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default().with(size))
            .unwrap();
        let editor = tree
            .spawn_child(
                parent,
                NodeKind::Text("start".into()),
                NodeStyle::default().with(|style| {
                    size(style);
                    style.focus_mode = fret_core::FocusMode::All;
                    style.background = marker;
                }),
            )
            .unwrap();
        tree.set_text_input(editor, Some(Default::default()));
        tree.set_text_selectable(editor, true);
        tree.set_event_actions(editor, &[(EventKind::PointerUp, ActionId(10))]);
        let mut projection = Projection::new(TreeId::ROOT);
        assert_eq!(
            projection.text.register_font_bytes(ttf_noto_sans::REGULAR),
            1
        );
        let layout = |tree: &mut UiTree, text: &mut TextLayoutCache| {
            tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])).with_text(text, 1.0));
        };
        layout(&mut tree, &mut projection.text);
        assert_eq!(tree.hit_test(root, point), Some(editor), "{transition:?}");
        let press = tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(mouse, point),
            Default::default(),
        );
        assert!(press.consumed);
        assert_eq!(tree.focused(), Some(editor));
        assert!(tree.capture_edit_pointer(PointerCapture {
            target: editor,
            id: mouse,
            button: PointerButton::Primary,
            pointer_lock: true,
            cancel_on_escape: true,
        }));
        assert_eq!(tree.take_pointer_lock_request(), Some(true));
        assert!(
            tree.dispatch(
                root,
                InputEvent::ImePreedit {
                    text: "仮".into(),
                    selection_utf16: None,
                },
                Default::default(),
            )
            .consumed
        );
        layout(&mut tree, &mut projection.text);
        assert_eq!(
            tree.ime_query(root, &mut projection.text).unwrap().node,
            editor
        );
        assert!(tree.marked_range_utf16(editor).is_some());
        let initial = projection.update(&mut tree, root);
        assert_eq!(initial.focus, projection.id(editor));
        assert!(node(&initial, projection.id(editor)).supports_action(Action::ReplaceSelectedText));
        let mut consumer = Tree::new(initial, true);
        let mut paint = PaintCache::new();
        let mut draws = DrawList::new();
        let painted_editor = |tree: &UiTree,
                              root,
                              text: &mut TextLayoutCache,
                              paint: &mut PaintCache,
                              draws: &mut DrawList| {
            extract_draw_list(tree, root, text, paint, 1.0, draws);
            draws
                .commands()
                .iter()
                .any(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == marker))
        };
        assert!(painted_editor(
            &tree,
            root,
            &mut projection.text,
            &mut paint,
            &mut draws
        ));

        let new_focus = match transition {
            DisplayNone => {
                tree.node_mut(parent)
                    .unwrap()
                    .edit_style(|style| style.display = Display::None)
                    .unwrap();
                None
            }
            SemanticHide => {
                tree.node_mut(parent)
                    .unwrap()
                    .set_semantics(Some(
                        SemanticsNode::default().with(|node| node.flags = F::HIDDEN),
                    ))
                    .unwrap();
                None
            }
            Disable => {
                tree.set_pseudo_state(parent, PseudoState::DISABLED, true);
                None
            }
            ReadOnly => {
                tree.set_pseudo_state(parent, PseudoState::READ_ONLY, true);
                Some(editor)
            }
            Reparent => {
                tree.append_child(destination, parent).unwrap();
                None
            }
            Remove => {
                assert!(tree.remove_subtree(parent));
                None
            }
            Blur => {
                let response =
                    tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
                assert!(response.consumed);
                assert_eq!(response.pointer_lock, Some(false));
                Some(editor)
            }
            Modal => {
                let dialog = tree.spawn(
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        size(style);
                        style.focus_mode = fret_core::FocusMode::All;
                    }),
                );
                tree.open_layer(root, Layer::new(dialog, LayerKind::Modal))
                    .unwrap();
                Some(dialog)
            }
        };
        if transition != Blur {
            assert_eq!(
                tree.take_pointer_lock_request(),
                Some(false),
                "{transition:?}"
            );
            assert_eq!(
                projection.act(
                    &mut tree,
                    editor,
                    Action::ReplaceSelectedText,
                    Some(ActionData::Value("stale".into()))
                ),
                ActionResult::Ignored,
                "{transition:?}"
            );
        }
        assert_eq!(tree.pointer_capture(mouse), None, "{transition:?}");
        assert_eq!(tree.focused(), new_focus, "{transition:?}");
        assert_eq!(tree.marked_range_utf16(editor), None, "{transition:?}");
        assert_eq!(
            tree.is_text_editing(editor),
            transition == Blur,
            "{transition:?}"
        );
        let release = tree.dispatch(
            root,
            PointerPhase::Up(PointerButton::Primary).at(mouse, point),
            Default::default(),
        );
        assert!(
            release.consumed && release.target.is_none(),
            "{transition:?}"
        );
        let content_before_late_ime = tree.kind(editor).cloned();
        let late_ime = tree.dispatch(
            root,
            InputEvent::TextCommit("late".into()),
            Default::default(),
        );
        assert_eq!(late_ime.consumed, transition == Modal, "{transition:?}");
        assert_eq!(
            tree.kind(editor),
            content_before_late_ime.as_ref(),
            "{transition:?}"
        );
        assert!(tree.pending_actions().is_empty(), "{transition:?}");

        layout(&mut tree, &mut projection.text);
        assert!(
            tree.ime_query(root, &mut projection.text).is_none(),
            "{transition:?}"
        );
        assert_eq!(
            tree.hit_test(root, point) == Some(editor),
            matches!(transition, Disable | ReadOnly | Blur),
            "{transition:?}"
        );
        assert_eq!(
            painted_editor(&tree, root, &mut projection.text, &mut paint, &mut draws),
            matches!(transition, Disable | ReadOnly | Blur | Modal),
            "{transition:?}"
        );
        if transition == Reparent {
            assert_eq!(tree.hit_test(destination, point), Some(editor));
            assert!(painted_editor(
                &tree,
                destination,
                &mut projection.text,
                &mut paint,
                &mut draws
            ));
        }
        if transition == ReadOnly {
            assert!(tree.set_text_selection_utf16(editor, [0, 5]));
            assert_eq!(tree.copy_selection(root), Some("start"));
        }
        let update = projection.update(&mut tree, root);
        assert_eq!(
            update.focus,
            new_focus
                .filter(|_| transition != Blur)
                .map_or(ROOT, |id| projection.id(id)),
            "{transition:?}"
        );
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
        let published = projection.published(&consumer, editor);
        assert_eq!(
            published.is_some(),
            matches!(transition, Disable | ReadOnly | Blur),
            "{transition:?}"
        );
        if let Some(published) = published {
            assert_eq!(published.data().is_disabled(), transition == Disable);
            assert_eq!(
                published.data().supports_action(Action::SetTextSelection),
                transition != Disable
            );
            assert_eq!(
                published
                    .data()
                    .supports_action(Action::ReplaceSelectedText),
                transition == Blur
            );
        }
    }
}

#[test]
fn vector_icons_project_as_images_when_named() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let label = tree
        .spawn_child(
            root,
            NodeKind::Text("Favorite".into()),
            NodeStyle::default(),
        )
        .unwrap();
    let icon = Icon::new([IconPath::new("M3 3H21V21H3Z", IconStyle::Fill)]);
    let mut spawn = || {
        tree.spawn_child(root, NodeKind::Icon(icon.clone()), NodeStyle::default())
            .unwrap()
    };
    let decorative = spawn();
    let named = spawn();
    let linked = spawn();
    tree.node_mut(named)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|node| node.label = Some("Status".into())),
            ))
        })
        .unwrap();
    tree.node_mut(linked)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|node| node.labelled_by = Some(label)),
            ))
        })
        .unwrap();

    let mut projection = Projection::new(TreeId::ROOT);
    let update = projection.update(&mut tree, root);
    assert_eq!(
        node(&update, projection.id(decorative)).role(),
        Role::GenericContainer
    );
    assert_eq!(node(&update, projection.id(named)).role(), Role::Image);
    assert_eq!(node(&update, projection.id(named)).label(), Some("Status"));
    assert_eq!(node(&update, projection.id(linked)).role(), Role::Image);
    assert_eq!(
        node(&update, projection.id(linked)).labelled_by(),
        [projection.id(label)]
    );
}

#[test]
fn modal_scope_blocks_stale_background_requests_and_keeps_its_descendant_overlays() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let background = box_node(&mut tree, Some(root));
    let unrelated = box_node(&mut tree, None);
    let unrelated_button = box_node(&mut tree, Some(unrelated));
    tree.set_click_action(background, Some(ActionId(1)));
    tree.set_click_action(unrelated_button, Some(ActionId(2)));
    tree.open_layer(root, Layer::new(unrelated, LayerKind::Popover))
        .unwrap();
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let covered = [root, background, unrelated, unrelated_button].map(|id| projection.id(id));

    assert!(tree.trigger(background, &EventKind::Click, ChangeSource::Mouse));
    let modal = box_node(&mut tree, None);
    let anchor = box_node(&mut tree, Some(modal));
    tree.node_mut(anchor)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::Button).with(|sem| {
                sem.described_by = Some(background);
            })))
        })
        .unwrap();
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    let popup = box_node(&mut tree, None);
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
        }),
    )
    .unwrap();
    let nested = box_node(&mut tree, None);
    let nested_button = box_node(&mut tree, Some(nested));
    tree.set_click_action(nested_button, Some(ActionId(3)));
    tree.open_layer(popup, Layer::new(nested, LayerKind::Popover))
        .unwrap();
    let other_surface = box_node(&mut tree, None);
    let foreign = box_node(&mut tree, None);
    tree.open_layer(
        other_surface,
        Layer::new(foreign, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
        }),
    )
    .unwrap();

    assert!(tree.close_layer(unrelated));
    tree.open_layer(root, Layer::new(unrelated, LayerKind::Popover))
        .unwrap();
    assert!(!tree.can_interact_in(
        root,
        unrelated_button,
        fret_core::behaviors::Interaction::Activate
    ));
    for id in [background, unrelated_button] {
        assert_eq!(
            projection.act(&mut tree, id, Action::Click, None),
            ActionResult::Ignored
        );
    }
    assert_eq!(tree.pending_actions().len(), 1);

    let opened = projection.update(&mut tree, root);
    assert!(opened.tree.is_none());
    assert_eq!(
        node(&opened, ROOT).children(),
        [modal, popup, nested].map(|id| projection.id(id))
    );
    assert!(node(&opened, projection.id(modal)).is_modal());
    assert!(
        node(&opened, projection.id(anchor))
            .described_by()
            .is_empty()
    );
    consumer.update_and_process_changes(opened, &mut IgnoreChanges);
    assert!(projection.bridge.published_id(foreign).is_none());
    for hidden in covered {
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(hidden, TreeId::ROOT)
                .is_none()
        );
    }
    assert!(
        matches!(projection.act(&mut tree, nested_button, Action::Click, None), ActionResult::Widget(request) if request.target == nested_button)
    );

    let old_nested = projection.id(nested);
    assert!(tree.close_layer(modal));
    let restored = projection.update(&mut tree, root);
    assert!(restored.tree.is_none());
    assert_eq!(
        node(&restored, ROOT).children(),
        [root, unrelated].map(|id| projection.id(id))
    );
    consumer.update_and_process_changes(restored, &mut IgnoreChanges);
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(projection.id(background), TreeId::ROOT)
            .is_some()
    );
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(old_nested, TreeId::ROOT)
            .is_none()
    );
    assert!(projection.updates(&mut tree, root).is_empty());
}

#[test]
fn mount_modal_suppresses_its_background_and_preserves_sibling_actions() {
    use std::sync::Arc;

    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let left = box_node(&mut tree, Some(root));
    let right = box_node(&mut tree, Some(root));
    let left_button = box_node(&mut tree, Some(left));
    let right_button = box_node(&mut tree, Some(right));
    let lifetime = Arc::new(());
    for (mount, button) in [(left, left_button), (right, right_button)] {
        tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 1, 1)
            .unwrap();
        tree.set_click_action(button, Some(ActionId(1)));
    }
    let dialog = box_node(&mut tree, Some(left));
    let dialog_button = box_node(&mut tree, Some(dialog));
    tree.set_click_action(dialog_button, Some(ActionId(2)));
    tree.park_layer(dialog).unwrap();
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);

    tree.open_layer(root, Layer::new(dialog, LayerKind::Modal))
        .unwrap();
    assert_eq!(
        tree.active_modal_for(root, left_button).unwrap().root,
        dialog
    );
    assert!(tree.active_modal_for(root, right_button).is_none());
    let activate = |projection: &Projection, tree: &mut UiTree, id| {
        projection.act(tree, id, Action::Click, None)
    };
    assert_eq!(
        activate(&projection, &mut tree, left_button),
        ActionResult::Ignored
    );
    assert!(matches!(
        activate(&projection, &mut tree, right_button),
        ActionResult::Widget(request) if request.target == right_button
    ));

    let opened = projection.update(&mut tree, root);
    assert!(node(&opened, projection.id(dialog)).is_modal());
    assert!(
        opened
            .nodes
            .iter()
            .all(|(id, _)| *id != projection.id(right_button))
    );
    replay(&mut consumer, opened);
    assert!(projection.published(&consumer, left_button).is_none());
    assert!(projection.published(&consumer, right_button).is_some());
    for button in [dialog_button, right_button] {
        assert!(matches!(
            activate(&projection, &mut tree, button),
            ActionResult::Widget(request) if request.target == button
        ));
    }

    assert!(tree.close_layer(dialog));
    replay(&mut consumer, projection.update(&mut tree, root));
    assert!(projection.published(&consumer, dialog).is_none());
    assert!(projection.published(&consumer, left_button).is_some());
    assert!(projection.published(&consumer, right_button).is_some());
}

#[test]
fn large_label_and_description_relations_preserve_order_and_filter_ineligible_targets() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let source = box_node(&mut tree, Some(root));
    let targets: Vec<_> = (0..256).map(|_| box_node(&mut tree, Some(root))).collect();
    let secret = targets[0];
    tree.node_mut(secret)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(R::Text).with(|sem| {
            sem.flags.insert(F::SECRET);
        })))
        .unwrap();
    let hidden = targets[42];
    tree.set_control_hidden(hidden, true);
    let removed = targets[85];
    assert!(tree.remove_subtree(removed));
    let mut semantic = SemanticsNode::new(R::Button);
    semantic.set_labelled_by_targets(
        targets
            .iter()
            .rev()
            .copied()
            .chain([source])
            .chain(targets.iter().copied()),
    );
    semantic.set_described_by_targets(
        targets
            .iter()
            .copied()
            .chain([source])
            .chain(targets.iter().rev().copied()),
    );
    tree.node_mut(source)
        .unwrap()
        .set_semantics(Some(semantic))
        .unwrap();
    let mut projection = Projection::new(TreeId::ROOT);
    let update = projection.update(&mut tree, root);
    let projected = node(&update, projection.id(source));
    let expected: Vec<_> = targets
        .into_iter()
        .filter(|id| ![secret, hidden, removed].contains(id))
        .map(|id| projection.id(id))
        .collect();
    assert_eq!(projected.described_by(), expected);
    assert!(
        projected
            .labelled_by()
            .iter()
            .copied()
            .eq(expected.iter().rev().copied())
    );
}

#[test]
fn reverse_links_follow_scope_visibility_privacy_and_removal_without_touching_siblings() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let source = box_node(&mut tree, Some(root));
    let stable = box_node(&mut tree, Some(root));
    let unrelated = box_node(&mut tree, Some(root));
    let branch = box_node(&mut tree, None);
    let target = box_node(&mut tree, Some(branch));
    let removed = box_node(&mut tree, None);
    assert!(tree.remove_subtree(removed));
    tree.node_mut(source)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::ComboBox).with(|sem| {
                sem.labelled_by = Some(target);
                sem.described_by = Some(target);
                sem.active_descendant = Some(target);
                sem.controls = vec![stable, target, stable, source, removed];
                sem.owns = vec![target, target, source];
            })))
        })
        .unwrap();
    let mut projection = Projection::new(TreeId::ROOT);
    let check = |projection: &Projection, delta: TreeUpdate, displayed: bool, active: bool| {
        let projected = node(&delta, projection.id(source));
        let linked = displayed.then(|| projection.id(target));
        assert_eq!(projected.labelled_by(), linked.as_slice());
        assert_eq!(projected.described_by(), linked.as_slice());
        assert_eq!(projected.owns(), linked.as_slice());
        assert_eq!(
            projected.active_descendant(),
            active.then(|| projection.id(target))
        );
        let controls: Vec<_> = [projection.id(stable)].into_iter().chain(linked).collect();
        assert_eq!(projected.controls(), controls);
    };
    let delta = projection.update(&mut tree, root);
    check(&projection, delta, false, false);

    tree.append_child(root, branch).unwrap();
    let delta = projection.update(&mut tree, root);
    check(&projection, delta, true, true);
    for (flags, shown, active) in [
        (F::DISABLED, true, false),
        (F::SECRET, false, false),
        (F::empty(), true, true),
    ] {
        tree.node_mut(target)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::new(R::Option).with(|sem| sem.flags = flags),
                ))
            })
            .unwrap();
        let delta = projection.update(&mut tree, root);
        assert!(
            !delta
                .nodes
                .iter()
                .any(|(id, _)| *id == projection.id(unrelated))
        );
        check(&projection, delta, shown, active);
    }
    tree.node_mut(branch)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    let delta = projection.update(&mut tree, root);
    check(&projection, delta, false, false);
    tree.node_mut(branch)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
        .unwrap();
    let delta = projection.update(&mut tree, root);
    check(&projection, delta, true, true);
    assert!(tree.remove_subtree(target));
    let delta = projection.update(&mut tree, root);
    check(&projection, delta, false, false);

    tree.node_mut(source)
        .and_then(|mut node| node.set_semantics(None))
        .unwrap();
    projection.update(&mut tree, root);
    tree.node_mut(stable)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|sem| sem.flags = F::SECRET),
            ))
        })
        .unwrap();
    assert!(
        !projection
            .update(&mut tree, root)
            .nodes
            .iter()
            .any(|(id, _)| *id == projection.id(source))
    );
}

#[test]
fn password_label_relation_follows_public_target_eligibility() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let password = box_node(&mut tree, Some(root));
    let label = box_node(&mut tree, Some(root));
    tree.node_mut(password)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::TextInput).with(|sem| {
                sem.flags = F::SECRET;
                sem.labelled_by = Some(label);
            })))
        })
        .unwrap();
    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    assert_eq!(
        node(&initial, projection.id(password)).labelled_by(),
        [projection.id(label)]
    );

    for (flags, linked) in [
        (F::SECRET, false),
        (F::empty(), true),
        (F::AGENT_HIDDEN, false),
        (F::empty(), true),
    ] {
        tree.node_mut(label)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|sem| sem.flags = flags)))
            })
            .unwrap();
        let update = projection.update(&mut tree, root);
        let expected = linked.then(|| projection.id(label));
        assert_eq!(
            node(&update, projection.id(password)).labelled_by(),
            expected.as_slice()
        );
    }
}

#[test]
fn projects_live_regions_virtual_collection_metadata_and_new_roles() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let list = box_node(&mut tree, Some(root));
    let item = box_node(&mut tree, Some(list));
    let combo = box_node(&mut tree, Some(root));
    tree.node_mut(list)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::new(R::ListBox).with(|sem| sem.size_of_set = Some(200)),
            ))
        })
        .unwrap();
    tree.node_mut(item)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::new(R::Option).with(|sem| sem.position_in_set = Some(143)),
            ))
        })
        .unwrap();
    tree.node_mut(combo)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::ComboBox).with(|sem| {
                sem.placeholder = Some("Choose a project".into());
                sem.has_popup = Some(HasPopup::ListBox);
                sem.orientation = Some(Orientation::Vertical);
                sem.flags = F::INVALID;
                sem.controls = vec![list];
                sem.active_descendant = Some(item);
            })))
        })
        .unwrap();
    let roles: Vec<_> = [
        (R::MultilineTextInput, Role::MultilineTextInput),
        (R::Switch, Role::Switch),
        (R::Slider, Role::Slider),
        (R::RadioButton, Role::RadioButton),
        (R::Table, Role::Table),
        (R::Row, Role::Row),
        (R::Cell, Role::Cell),
    ]
    .into_iter()
    .map(|(role, expected)| {
        let id = box_node(&mut tree, Some(root));
        tree.node_mut(id)
            .and_then(|mut node| node.set_semantics(Some(SemanticsNode::new(role))))
            .unwrap();
        (id, expected)
    })
    .collect();
    let status = box_node(&mut tree, Some(root));
    let alert = box_node(&mut tree, Some(root));
    for (id, role, live, label) in [
        (status, R::Status, LiveRegion::Polite, "Opening project"),
        (alert, R::Alert, LiveRegion::Assertive, "Connection lost"),
    ] {
        tree.node_mut(id)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::new(role).with(|sem| {
                    sem.live = Some(live);
                    sem.label = Some(label.into());
                })))
            })
            .unwrap();
    }
    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    assert_eq!(node(&initial, projection.id(list)).size_of_set(), Some(200));
    let option = node(&initial, projection.id(item));
    assert_eq!(option.position_in_set(), Some(142));
    assert_eq!(option.size_of_set(), None);
    let combo_node = node(&initial, projection.id(combo));
    assert_eq!(combo_node.role(), Role::ComboBox);
    assert_eq!(combo_node.has_popup(), Some(accesskit::HasPopup::Listbox));
    assert_eq!(
        combo_node.orientation(),
        Some(accesskit::Orientation::Vertical)
    );
    assert_eq!(combo_node.placeholder(), Some("Choose a project"));
    assert_eq!(combo_node.invalid(), Some(accesskit::Invalid::True));
    assert_eq!(combo_node.active_descendant(), Some(projection.id(item)));
    for (id, role) in roles {
        let node = node(&initial, projection.id(id));
        assert_eq!(node.role(), role);
        if matches!(role, Role::Switch | Role::RadioButton) {
            assert_eq!(node.toggled(), Some(Toggled::False));
        }
    }
    for (id, role, live) in [
        (status, Role::Status, accesskit::Live::Polite),
        (alert, Role::Alert, accesskit::Live::Assertive),
    ] {
        let node = node(&initial, projection.id(id));
        assert_eq!(node.role(), role);
        assert_eq!(node.live(), Some(live));
    }

    tree.node_mut(item)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::new(R::Option).with(|sem| sem.position_in_set = Some(0)),
            ))
        })
        .unwrap();
    tree.node_mut(status)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(R::Status).with(|sem| {
                sem.label = Some("Project opened".into());
                sem.live = Some(LiveRegion::Polite);
            })))
        })
        .unwrap();
    let delta = projection.update(&mut tree, root);
    assert_eq!(delta.nodes.len(), 2);
    assert_eq!(node(&delta, projection.id(item)).position_in_set(), None);
    let status = node(&delta, projection.id(status));
    assert_eq!(status.label(), Some("Project opened"));
    assert_eq!(status.live(), Some(accesskit::Live::Polite));
}

#[test]
fn collection_members_inherit_counts_from_their_nearest_container() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let table = box_node(&mut tree, Some(root));
    let row_band = box_node(&mut tree, Some(table));
    let row = box_node(&mut tree, Some(row_band));
    let cell = box_node(&mut tree, Some(row));
    let list = box_node(&mut tree, Some(root));
    let content = box_node(&mut tree, Some(list));
    let item = box_node(&mut tree, Some(content));
    for (id, role, position, count) in [
        (table, R::Table, None, Some(12)),
        (row, R::Row, Some(10), Some(4)),
        (cell, R::Cell, Some(3), None),
        (list, R::ListBox, None, Some(200)),
        (item, R::Option, Some(143), None),
    ] {
        tree.node_mut(id)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::new(role).with(|sem| {
                    sem.position_in_set = position;
                    sem.size_of_set = count;
                })))
            })
            .unwrap();
    }

    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    let mut consumer = Tree::new(initial, true);
    let check = |projection: &Projection, consumer: &Tree, rows, columns, items| {
        let get = |id| {
            consumer
                .state()
                .node_by_tree_local_id(projection.id(id), TreeId::ROOT)
                .unwrap()
        };
        assert_eq!(get(table).data().row_count(), Some(rows));
        assert_eq!(get(table).data().column_count(), Some(columns));
        assert_eq!(get(row).data().row_index(), Some(9));
        assert_eq!(get(cell).data().column_index(), Some(2));
        for (id, index, inherited) in [(row, 9, rows), (cell, 2, columns), (item, 142, items)] {
            let node = get(id);
            assert_eq!(node.position_in_set(), Some(index));
            assert_eq!(
                node.size_of_set_from_container(&common_filter),
                Some(inherited)
            );
        }
        assert_eq!(get(cell).size_of_set(), None);
        assert_eq!(get(item).size_of_set(), None);
    };
    check(&projection, &consumer, 12, 4, 200);

    for (id, size) in [(table, 13), (row, 6), (list, 250)] {
        let sem = tree.authored_semantics(id).unwrap().clone();
        tree.node_mut(id)
            .and_then(|mut node| {
                node.set_semantics(Some(sem.with(|sem| sem.size_of_set = Some(size))))
            })
            .unwrap();
    }
    let delta = projection.update(&mut tree, root);
    assert!(
        delta
            .nodes
            .iter()
            .all(|(id, _)| ![cell, item].map(|id| projection.id(id)).contains(id))
    );
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    check(&projection, &consumer, 13, 6, 250);

    tree.node_mut(row)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(R::Row).with(|sem| {
            sem.position_in_set = Some(10);
            sem.size_of_set = Some(9);
        })))
        .unwrap();
    replay(&mut consumer, projection.update(&mut tree, root));
    check(&projection, &consumer, 13, 9, 250);

    assert!(tree.remove_subtree(row_band));
    replay(&mut consumer, projection.update(&mut tree, root));
    let state = consumer.state();
    let table = state
        .node_by_tree_local_id(projection.id(table), TreeId::ROOT)
        .unwrap();
    assert_eq!(table.data().row_count(), Some(13));
    assert_eq!(table.data().column_count(), None);
}

#[test]
fn explicit_column_counts_survive_empty_or_unmounted_rows() {
    for role in [R::Grid, R::Table] {
        let mut tree = UiTree::new();
        let root = box_node(&mut tree, None);
        let table = box_node(&mut tree, Some(root));
        tree.node_mut(table)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(role).with(|node| {
                node.size_of_set = Some(12);
                node.properties_mut().column_count = Some(8);
            })))
            .unwrap();
        let mut projection = Projection::new(TreeId::ROOT);
        let mut consumer = Tree::new(projection.update(&mut tree, root), true);
        let table_id = projection.id(table);
        let columns = |consumer: &Tree| {
            consumer
                .state()
                .node_by_tree_local_id(table_id, TreeId::ROOT)
                .unwrap()
                .data()
                .column_count()
        };
        assert_eq!(columns(&consumer), Some(8));

        let row = box_node(&mut tree, Some(table));
        tree.node_mut(row)
            .unwrap()
            .set_semantics(Some(
                SemanticsNode::new(R::Row).with(|node| node.size_of_set = Some(4)),
            ))
            .unwrap();
        replay(&mut consumer, projection.update(&mut tree, root));
        assert_eq!(columns(&consumer), Some(8));

        let mut semantic = ControlSemantics {
            role,
            ..Default::default()
        };
        semantic.properties_mut().column_count = Some(10);
        tree.set_control_semantics(table, Some(semantic));
        assert!(tree.remove_subtree(row));
        replay(&mut consumer, projection.update(&mut tree, root));
        assert_eq!(columns(&consumer), Some(10));
    }
}

#[test]
fn button_press_state_is_explicit_in_consumer_replay() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let toggle = box_node(&mut tree, Some(root));
    let plain = box_node(&mut tree, Some(root));
    let checked = box_node(&mut tree, Some(root));
    let mixed = box_node(&mut tree, Some(root));
    for (node, flags) in [(checked, F::CHECKED), (mixed, F::MIXED)] {
        let mut semantics = SemanticsNode::new(R::Button);
        semantics.flags = flags;
        tree.node_mut(node)
            .unwrap()
            .set_semantics(Some(semantics))
            .unwrap();
    }
    tree.node_mut(plain)
        .unwrap()
        .set_semantics(Some(SemanticsNode::new(R::Button)))
        .unwrap();
    let set_pressed = |tree: &mut UiTree, pressed: Option<bool>| {
        tree.set_control_semantics(
            toggle,
            Some(ControlSemantics {
                role: R::Button,
                pressed,
                ..Default::default()
            }),
        );
    };
    let projected = |consumer: &Tree, id| {
        let node = consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap();
        assert_eq!(node.role(), Role::Button);
        node.toggled()
    };
    set_pressed(&mut tree, Some(false));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let [toggle_id, plain_id, checked_id, mixed_id] =
        [toggle, plain, checked, mixed].map(|id| projection.id(id));
    assert_eq!(projected(&consumer, toggle_id), Some(Toggled::False));
    assert_eq!(projected(&consumer, plain_id), None);
    assert_eq!(projected(&consumer, checked_id), Some(Toggled::True));
    assert_eq!(projected(&consumer, mixed_id), Some(Toggled::Mixed));
    for (pressed, expected) in [(Some(true), Some(Toggled::True)), (None, None)] {
        set_pressed(&mut tree, pressed);
        replay(&mut consumer, projection.update(&mut tree, root));
        assert_eq!(projected(&consumer, toggle_id), expected);
        assert_eq!(projected(&consumer, plain_id), None);
    }
}

#[test]
fn table_columns_follow_intermediate_roles_and_child_order_incrementally() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let table = box_node(&mut tree, Some(root));
    let group = box_node(&mut tree, Some(table));
    let nested = box_node(&mut tree, Some(group));
    let narrow = box_node(&mut tree, Some(group));
    let wide = box_node(&mut tree, Some(nested));
    let set = |tree: &mut UiTree, node, role, columns| {
        let mut semantic = SemanticsNode::new(role);
        semantic.size_of_set = columns;
        tree.node_mut(node)
            .unwrap()
            .set_semantics(Some(semantic))
            .unwrap();
    };
    set(&mut tree, table, R::Table, None);
    set(&mut tree, wide, R::Row, Some(5));
    set(&mut tree, narrow, R::Row, Some(2));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let columns = |consumer: &Tree, table_id| {
        consumer
            .state()
            .node_by_tree_local_id(table_id, TreeId::ROOT)
            .unwrap()
            .data()
            .column_count()
    };
    assert_eq!(columns(&consumer, projection.id(table)), Some(5));

    for (role, order, expected) in [
        (R::Grid, [nested, narrow], 2),
        (R::Box, [nested, narrow], 5),
        (R::Box, [narrow, nested], 2),
    ] {
        set(&mut tree, nested, role, None);
        tree.reorder_children(group, &order).unwrap();
        replay(&mut consumer, projection.update(&mut tree, root));
        let mut fresh = Projection::new(TreeId::ROOT);
        let snapshot = Tree::new(fresh.update(&mut tree, root), true);
        assert_eq!(
            columns(&consumer, projection.id(table)),
            columns(&snapshot, fresh.id(table))
        );
        assert_eq!(columns(&consumer, projection.id(table)), Some(expected));
    }
}

#[test]
fn editable_combo_box_replays_native_text_edits_and_notifies_its_controller() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let trigger = box_node(&mut tree, Some(root));
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("initial".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    for id in [trigger, editor] {
        tree.node_mut(id)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(R::ComboBox)))
            .unwrap();
    }
    tree.set_text_input(editor, Some(Default::default()));
    assert!(tree.set_focus_in(root, editor));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let check = |projection: &Projection, consumer: &Tree, value| {
        let get = |id| {
            consumer
                .state()
                .node_by_tree_local_id(projection.id(id), TreeId::ROOT)
                .unwrap()
        };
        assert_eq!(get(trigger).role(), Role::ComboBox);
        assert_eq!(get(editor).role(), Role::EditableComboBox);
        assert_eq!(get(editor).raw_value(), Some(value));
        assert!(get(editor).data().supports_action(Action::SetValue));
        assert!(
            get(editor)
                .data()
                .supports_action(Action::ReplaceSelectedText)
        );
    };
    check(&projection, &consumer, "initial");

    for (action, value, expected) in [
        (Action::SetValue, "abc", "abc"),
        (Action::ReplaceSelectedText, "z", "azc"),
    ] {
        if action == Action::ReplaceSelectedText {
            assert!(tree.set_text_selection_utf16(editor, [1, 2]));
            replay(&mut consumer, projection.update(&mut tree, root));
        }
        let expected_notification =
            fret_core::semantics::SemanticActionRequest::new(&tree, editor, A::EDIT_TEXT, None);
        assert_eq!(
            projection.act(
                &mut tree,
                editor,
                action,
                Some(ActionData::Value(value.into())),
            ),
            ActionResult::Widget(expected_notification)
        );
        replay(&mut consumer, projection.update(&mut tree, root));
        check(&projection, &consumer, expected);
    }
}

#[test]
fn editable_spin_button_preserves_explicit_value_text_and_numeric_value() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let editor = tree
        .spawn_child(root, NodeKind::Text("12".into()), NodeStyle::default())
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    let set_valuetext = |tree: &mut UiTree, value: Option<&str>| {
        tree.node_mut(editor)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(R::SpinButton).with(|sem| {
                sem.numeric = Some(fret_core::semantics::SemanticsNumeric {
                    value: 12.0,
                    min: 0.0,
                    max: 24.0,
                    step: 1.0,
                });
                sem.properties_mut().valuetext = value.map(Into::into);
            })))
            .unwrap();
    };
    set_valuetext(&mut tree, Some("12 hours"));
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let editor_id = projection.id(editor);
    let check = |consumer: &Tree, value| {
        let node = consumer
            .state()
            .node_by_tree_local_id(editor_id, TreeId::ROOT)
            .unwrap();
        assert_eq!(node.role(), Role::SpinButton);
        assert_eq!(node.raw_value(), Some(value));
        assert_eq!(node.numeric_value(), Some(12.0));
    };
    check(&consumer, "12 hours");

    set_valuetext(&mut tree, None);
    replay(&mut consumer, projection.update(&mut tree, root));
    check(&consumer, "12");
}

#[test]
fn flat_tree_item_keeps_model_metadata_and_rejects_a_recycled_disclosure_id() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let row = box_node(&mut tree, Some(root));
    let bind = |tree: &mut UiTree, level, position, size, open| {
        tree.node_mut(row)
            .unwrap()
            .set_semantics(Some(SemanticsNode::new(R::TreeItem).with(|sem| {
                sem.level = Some(level);
                sem.position_in_set = Some(position);
                sem.size_of_set = Some(size);
                (sem.flags, sem.actions) = if open {
                    (F::EXPANDED, A::COLLAPSE)
                } else {
                    (F::COLLAPSED, A::EXPAND)
                };
            })))
            .unwrap();
    };
    bind(&mut tree, 3, 2, 5, false);
    let mut projection = Projection::new(TreeId::ROOT);
    let mut consumer = Tree::new(projection.update(&mut tree, root), true);
    let old_id = projection.id(row);
    fn get(consumer: &Tree, id: AccessId) -> Option<NodeRef<'_>> {
        consumer.state().node_by_tree_local_id(id, TreeId::ROOT)
    }
    let (target_node, target_tree) = {
        let row = get(&consumer, old_id).unwrap();
        assert_eq!(row.role(), Role::TreeItem);
        assert_eq!(row.level(), Some(3));
        assert_eq!(row.position_in_set(), Some(1));
        assert_eq!(row.size_of_set(), Some(5));
        assert_eq!(row.data().is_expanded(), Some(false));
        assert!(row.data().supports_action(Action::Expand));
        row.locate()
    };
    let request = ActionRequest {
        action: Action::Expand,
        target_node,
        target_tree,
        data: None,
    };
    assert!(matches!(
        projection.bridge.action(&mut tree, request.clone()),
        ActionResult::Widget(request) if request.target == row && request.action == A::EXPAND
    ));

    tree.retire_occupant(row).unwrap();
    bind(&mut tree, 0, 1, 2, true);
    assert_eq!(
        projection.bridge.action(&mut tree, request.clone()),
        ActionResult::Ignored
    );
    consumer.update_and_process_changes(projection.update(&mut tree, root), &mut IgnoreChanges);
    assert!(get(&consumer, old_id).is_none());
    let new_id = projection.id(row);
    let published = get(&consumer, new_id).unwrap();
    assert_eq!(published.level(), Some(0));
    assert_eq!(published.position_in_set(), Some(0));
    assert_eq!(published.size_of_set(), Some(2));
    assert_eq!(published.data().is_expanded(), Some(true));
    assert!(published.data().supports_action(Action::Collapse));
    assert_eq!(
        projection.bridge.action(&mut tree, request),
        ActionResult::Ignored
    );
}

#[test]
fn native_and_grafted_focus_follow_window_activation() {
    for tree_id in [TreeId::ROOT, TreeId(Uuid::from_u128(1))] {
        let mut tree = UiTree::new();
        let root = box_node(&mut tree, None);
        let target = box_node(&mut tree, Some(root));
        tree.node_mut(target)
            .and_then(|mut node| {
                node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
            })
            .unwrap();
        assert!(tree.set_focus_in(root, target));
        let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
        let mut projection = Projection::new(tree_id);
        let mut initial = projection.updates(&mut tree, root).into_iter();
        let native = initial.next().unwrap();
        assert_eq!((native.tree_id, native.focus), (TreeId::ROOT, ROOT));
        let metadata = native.tree.as_ref().unwrap();
        assert_eq!(metadata.toolkit_name.as_deref(), Some("Fret"));
        assert_eq!(
            metadata.toolkit_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        let graft = (tree_id != TreeId::ROOT).then(|| node(&native, ROOT).children()[0]);
        let mut consumer = Tree::new(native, true);
        if graft.is_some() {
            let subtree = initial.next().unwrap();
            assert_eq!((subtree.tree_id, subtree.focus), (tree_id, ROOT));
            assert_eq!(
                subtree.tree.as_ref().unwrap().toolkit_name.as_deref(),
                Some("Fret")
            );
            consumer.update_and_process_changes(subtree, &mut IgnoreChanges);
        }
        assert!(initial.next().is_none());
        assert_eq!(
            consumer.state().focus().unwrap().locate(),
            (ROOT, TreeId::ROOT)
        );

        for active in [true, false, true] {
            let _ = tree.dispatch(root, InputEvent::WindowFocus(active), Default::default());
            let updates = projection.updates(&mut tree, root);
            let focus = if active { projection.id(target) } else { ROOT };
            if let Some(graft) = graft {
                let [first, second] = updates.as_slice() else {
                    panic!("expected native and graft updates");
                };
                let native = (TreeId::ROOT, if active { graft } else { ROOT });
                let subtree = (tree_id, focus);
                let expected = if active {
                    [subtree, native]
                } else {
                    [native, subtree]
                };
                assert_eq!(
                    [(first.tree_id, first.focus), (second.tree_id, second.focus)],
                    expected
                );
            } else {
                let [only] = updates.as_slice() else {
                    panic!("expected one native update");
                };
                assert_eq!((only.tree_id, only.focus), (TreeId::ROOT, focus));
            }
            for update in updates {
                assert!(update.tree.is_none());
                consumer.update_and_process_changes(update, &mut IgnoreChanges);
            }
            assert_eq!(tree.focused(), Some(target));
            assert_eq!(
                consumer.state().focus().unwrap().locate(),
                (focus, if active { tree_id } else { TreeId::ROOT })
            );
            assert!(projection.updates(&mut tree, root).is_empty());
        }

        tree.rotate_semantic_ids(root);
        let delta = projection.update(&mut tree, root);
        let new_root = projection.id(root);
        let new_focus = projection.id(target);
        assert_eq!(delta.tree_id, tree_id);
        assert_eq!(node(&delta, ROOT).children(), [new_root]);
        assert_eq!(delta.focus, new_focus);
        consumer.update_and_process_changes(delta, &mut IgnoreChanges);
        assert_eq!(
            consumer.state().focus().unwrap().locate(),
            (new_focus, tree_id)
        );
    }
}

#[test]
fn scroll_routes_in_logical_pixels_and_preserves_descendant_projections() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    tree.node_mut(root)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(50.0);
                style.direction = LayoutDirection::Rtl;
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
            })
        })
        .unwrap();
    let content = box_node(&mut tree, Some(root));
    tree.node_mut(content)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.width = Length::Px(300.0);
                style.height = Length::Px(300.0);
                style.flex_shrink = 0.0;
            })
        })
        .unwrap();
    let item = box_node(&mut tree, Some(content));
    tree.node_mut(item)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.position = Position::Absolute;
                style.inset.right = Some(Length::Px(0.0));
                style.inset.top = Length::Px(160.0);
                style.width = Length::Px(40.0);
                style.height = Length::Px(20.0);
            })
        })
        .unwrap();
    let solve = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 400.0])));
    };
    solve(&mut tree);
    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    let scroller = node(&initial, projection.id(root));
    let transform = scroller.children()[0];
    let contents = node(&initial, transform).children()[0];
    assert_eq!(scroller.role(), Role::ScrollView);
    assert_eq!(
        (scroller.scroll_x_min(), scroller.scroll_x_max()),
        (Some(-200.0), Some(0.0))
    );
    assert_eq!(
        (scroller.scroll_y_min(), scroller.scroll_y_max()),
        (Some(0.0), Some(250.0))
    );
    assert_eq!(
        (scroller.scroll_x(), scroller.scroll_y()),
        (Some(0.0), Some(0.0))
    );
    let offset = |x, y| Some(ActionData::SetScrollOffset(Point::new(x, y)));
    let page = Some(ActionData::ScrollUnit(ScrollUnit::Page));
    let item_step = Some(ActionData::ScrollUnit(ScrollUnit::Item));
    let steps = [
        (
            item,
            Action::ScrollIntoView,
            Some(ActionData::ScrollHint(ScrollHint::BottomRight)),
            [0.0, 130.0],
        ),
        (
            root,
            Action::SetScrollOffset,
            offset(-30.0, 90.0),
            [-30.0, 90.0],
        ),
        (root, Action::ScrollUp, page.clone(), [-30.0, 40.0]),
        (root, Action::ScrollDown, page.clone(), [-30.0, 90.0]),
        (root, Action::ScrollLeft, page.clone(), [-130.0, 90.0]),
        (root, Action::ScrollRight, page, [-30.0, 90.0]),
        (root, Action::ScrollRight, item_step, [-6.0, 90.0]),
        (
            root,
            Action::SetScrollOffset,
            offset(-500.0, 500.0),
            [-200.0, 250.0],
        ),
    ];
    for (id, action, _, _) in &steps {
        assert!(node(&initial, projection.id(*id)).supports_action(*action));
    }
    let mut consumer = Tree::new(initial, true);
    for (id, action, data, [x, y]) in steps {
        assert_eq!(
            projection.act(&mut tree, id, action, data),
            ActionResult::Handled
        );
        assert_eq!(tree.scroll_offset(root), [x, y]);
        let delta = projection.update(&mut tree, root);
        assert_eq!(delta.nodes.len(), 2);
        let scroller = node(&delta, projection.id(root));
        assert_eq!(scroller.children(), [transform]);
        let [x, y] = [x, y].map(f64::from);
        assert_eq!(
            (scroller.scroll_x(), scroller.scroll_y()),
            (Some(x), Some(y))
        );
        let transform_node = node(&delta, transform);
        assert_eq!(transform_node.children(), [contents]);
        assert_eq!(
            transform_node.transform(),
            Some(&Affine::translate((-x, -y)))
        );
        consumer.update_and_process_changes(delta, &mut IgnoreChanges);
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(projection.id(item), TreeId::ROOT)
                .is_some()
        );
    }

    for (id, action, data) in [
        (root, Action::SetScrollOffset, None),
        (root, Action::SetScrollOffset, offset(f64::MAX, 0.0)),
        (root, Action::SetScrollOffset, offset(0.0, f64::NAN)),
        (root, Action::ScrollDown, offset(0.0, 1.0)),
        (item, Action::SetScrollOffset, offset(0.0, 1.0)),
        (root, Action::ScrollIntoView, None),
    ] {
        assert_eq!(
            projection.act(&mut tree, id, action, data),
            ActionResult::Ignored
        );
    }
    assert_eq!(tree.scroll_offset(root), [-200.0, 250.0]);
    assert!(projection.updates(&mut tree, root).is_empty());

    tree.node_mut(content)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(350.0)))
        .unwrap();
    solve(&mut tree);
    let resized = projection.update(&mut tree, root);
    assert_eq!(
        node(&resized, projection.id(root)).scroll_y_max(),
        Some(300.0)
    );
    assert_eq!(node(&resized, projection.id(root)).scroll_y(), Some(250.0));
    assert!(
        !resized
            .nodes
            .iter()
            .any(|(id, _)| [transform, contents, projection.id(item)].contains(id))
    );
    consumer.update_and_process_changes(resized, &mut IgnoreChanges);
}

#[test]
fn context_menu_blur_and_tooltip_actions_stay_in_the_projected_surface() {
    let mut tree = UiTree::new();
    let window = box_node(&mut tree, None);
    let layer = box_node(&mut tree, None);
    let surface = box_node(&mut tree, Some(layer));
    let anchor = box_node(&mut tree, Some(surface));
    let tooltip = box_node(&mut tree, None);
    tree.node_mut(anchor)
        .and_then(|mut node| node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All))
        .unwrap();
    tree.node_mut(surface)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 90.0)))
        .unwrap();
    tree.node_mut(anchor)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 10.0, 50.0, 20.0)))
        .unwrap();
    tree.open_layer(window, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    tree.set_event_actions(layer, &[(EventKind::ContextMenu, ActionId(1))]);
    tree.set_tooltip(anchor, Some(Tooltip::new(tooltip)))
        .unwrap();

    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, surface);
    for action in [
        Action::Focus,
        Action::Blur,
        Action::ShowTooltip,
        Action::HideTooltip,
    ] {
        assert!(node(&initial, projection.id(anchor)).supports_action(action));
    }
    assert_eq!(
        projection.act(&mut tree, anchor, Action::ShowContextMenu, None),
        ActionResult::Ignored
    );
    assert_eq!(
        projection.act(&mut tree, anchor, Action::Blur, None),
        ActionResult::Ignored
    );
    assert!(tree.pending_actions().is_empty());

    tree.set_event_actions(surface, &[(EventKind::ContextMenu, ActionId(2))]);
    let local = projection.update(&mut tree, surface);
    assert!(node(&local, projection.id(surface)).supports_action(Action::ShowContextMenu));
    assert_eq!(
        projection.act(
            &mut tree,
            anchor,
            Action::ShowContextMenu,
            Some(ActionData::NumericValue(0.0))
        ),
        ActionResult::Ignored
    );
    assert!(tree.pending_actions().is_empty());
    assert_eq!(
        projection.act(&mut tree, anchor, Action::ShowContextMenu, None),
        ActionResult::Handled
    );
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger {
        source, action: ActionId(2), source_kind: ChangeSource::Programmatic, ..
    }] if *source == surface)
    );

    assert_eq!(
        projection.act(&mut tree, anchor, Action::Focus, None),
        ActionResult::Handled
    );
    assert_eq!(
        projection.act(&mut tree, anchor, Action::ShowTooltip, None),
        ActionResult::Handled
    );
    assert_eq!(tree.layer_surface(tooltip), Some(surface));
    let opened = projection.update(&mut tree, surface);
    assert_eq!(opened.focus, projection.id(anchor));
    assert_eq!(
        node(&opened, ROOT).children(),
        [surface, tooltip].map(|id| projection.id(id))
    );
    assert_eq!(
        projection.act(&mut tree, anchor, Action::Blur, None),
        ActionResult::Handled
    );
    assert_eq!(tree.focused(), None);
    assert_eq!(projection.update(&mut tree, surface).focus, ROOT);
    assert_eq!(
        projection.act(&mut tree, anchor, Action::HideTooltip, None),
        ActionResult::Handled
    );
    assert!(!tree.layers().contains(tooltip));
    let hidden = projection.update(&mut tree, surface);
    assert_eq!(node(&hidden, ROOT).children(), [projection.id(surface)]);

    assert!(tree.remove_subtree(anchor));
    assert_eq!(
        projection.act(&mut tree, anchor, Action::ShowTooltip, None),
        ActionResult::Ignored
    );
}
