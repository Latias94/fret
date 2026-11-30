use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler, common_filter};
use fret_a11y::accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId as AccessId, Point, Role, ScrollHint,
    ScrollUnit, Toggled, TreeId, TreeUpdate, Uuid,
};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_core::{
    ActionId, ChangeSource, EventKind, InputEvent, NodeId, NodeKind, NodeStyle, UiAction, UiTree,
    behaviors::{Layer, LayerKind, Tooltip},
    layout::{
        Display, LayoutDirection, Length, Overflow, Position, Size, ViewportMetrics, layout_tree,
    },
    semantics::{
        HasPopup, LiveRegion, Orientation, SemanticsFlags as F, SemanticsNode, SemanticsRole as R,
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
                target_node: access_id(id),
            },
        )
    }
}

fn access_id(id: NodeId) -> AccessId {
    AccessId(id.semantics_id())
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
    tree.set_semantics(
        named,
        Some(SemanticsNode::default().with(|node| node.label = Some("Status".into()))),
    );
    tree.set_semantics(
        linked,
        Some(SemanticsNode::default().with(|node| node.labelled_by = Some(label))),
    );

    let update = Projection::new(TreeId::ROOT).update(&mut tree, root);
    assert_eq!(
        node(&update, access_id(decorative)).role(),
        Role::GenericContainer
    );
    assert_eq!(node(&update, access_id(named)).role(), Role::Image);
    assert_eq!(node(&update, access_id(named)).label(), Some("Status"));
    assert_eq!(node(&update, access_id(linked)).role(), Role::Image);
    assert_eq!(
        node(&update, access_id(linked)).labelled_by(),
        [access_id(label)]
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

    assert!(tree.trigger(background, &EventKind::Click, ChangeSource::Mouse));
    let modal = box_node(&mut tree, None);
    let anchor = box_node(&mut tree, Some(modal));
    tree.set_semantics(
        anchor,
        Some(SemanticsNode::new(R::Button).with(|sem| {
            sem.described_by = Some(background);
        })),
    );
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
    assert!(tree.can_interact_in(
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
        [modal, popup, nested].map(access_id)
    );
    assert!(node(&opened, access_id(modal)).is_modal());
    assert!(node(&opened, access_id(anchor)).described_by().is_empty());
    consumer.update_and_process_changes(opened, &mut IgnoreChanges);
    for hidden in [root, background, unrelated, unrelated_button, foreign] {
        assert!(
            consumer
                .state()
                .node_by_tree_local_id(access_id(hidden), TreeId::ROOT)
                .is_none()
        );
    }
    assert!(
        matches!(projection.act(&mut tree, nested_button, Action::Click, None), ActionResult::Widget(request) if request.target == nested_button)
    );

    assert!(tree.close_layer(modal));
    let restored = projection.update(&mut tree, root);
    assert!(restored.tree.is_none());
    assert_eq!(
        node(&restored, ROOT).children(),
        [root, unrelated].map(access_id)
    );
    consumer.update_and_process_changes(restored, &mut IgnoreChanges);
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(access_id(background), TreeId::ROOT)
            .is_some()
    );
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(access_id(nested), TreeId::ROOT)
            .is_none()
    );
    assert!(projection.updates(&mut tree, root).is_empty());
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
    tree.set_semantics(
        source,
        Some(SemanticsNode::new(R::ComboBox).with(|sem| {
            sem.labelled_by = Some(target);
            sem.described_by = Some(target);
            sem.active_descendant = Some(target);
            sem.controls = vec![stable, target, stable, source, removed];
            sem.owns = vec![target, target, source];
        })),
    );
    let mut projection = Projection::new(TreeId::ROOT);
    let check = |delta: &TreeUpdate, displayed: bool, active: bool| {
        let projected = node(delta, access_id(source));
        let linked = displayed.then_some(access_id(target));
        assert_eq!(projected.labelled_by(), linked.as_slice());
        assert_eq!(projected.described_by(), linked.as_slice());
        assert_eq!(projected.owns(), linked.as_slice());
        assert_eq!(
            projected.active_descendant(),
            active.then_some(access_id(target))
        );
        let controls: Vec<_> = [access_id(stable)].into_iter().chain(linked).collect();
        assert_eq!(projected.controls(), controls);
    };
    check(&projection.update(&mut tree, root), false, false);

    tree.append_child(root, branch).unwrap();
    check(&projection.update(&mut tree, root), true, true);
    for (flags, shown, active) in [
        (F::DISABLED, true, false),
        (F::SECRET, false, false),
        (F::empty(), true, true),
    ] {
        tree.set_semantics(
            target,
            Some(SemanticsNode::new(R::Option).with(|sem| sem.flags = flags)),
        );
        let delta = projection.update(&mut tree, root);
        check(&delta, shown, active);
        assert!(
            !delta
                .nodes
                .iter()
                .any(|(id, _)| *id == access_id(unrelated))
        );
    }
    tree.style_mut(branch, |style| style.display = Display::None)
        .unwrap();
    check(&projection.update(&mut tree, root), false, false);
    tree.style_mut(branch, |style| style.display = Display::Flex)
        .unwrap();
    check(&projection.update(&mut tree, root), true, true);
    assert!(tree.remove_subtree(target));
    check(&projection.update(&mut tree, root), false, false);

    tree.set_semantics(source, None);
    projection.update(&mut tree, root);
    tree.set_semantics(
        stable,
        Some(SemanticsNode::default().with(|sem| sem.flags = F::SECRET)),
    );
    assert!(
        !projection
            .update(&mut tree, root)
            .nodes
            .iter()
            .any(|(id, _)| *id == access_id(source))
    );
}

#[test]
fn projects_live_regions_virtual_collection_metadata_and_new_roles() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let list = box_node(&mut tree, Some(root));
    let item = box_node(&mut tree, Some(list));
    let combo = box_node(&mut tree, Some(root));
    tree.set_semantics(
        list,
        Some(SemanticsNode::new(R::ListBox).with(|sem| sem.size_of_set = Some(200))),
    );
    tree.set_semantics(
        item,
        Some(SemanticsNode::new(R::Option).with(|sem| sem.position_in_set = Some(143))),
    );
    tree.set_semantics(
        combo,
        Some(SemanticsNode::new(R::ComboBox).with(|sem| {
            sem.placeholder = Some("Choose a project".into());
            sem.has_popup = Some(HasPopup::ListBox);
            sem.orientation = Some(Orientation::Vertical);
            sem.flags = F::INVALID;
            sem.controls = vec![list];
            sem.active_descendant = Some(item);
        })),
    );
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
        tree.set_semantics(id, Some(SemanticsNode::new(role)));
        (id, expected)
    })
    .collect();
    let status = box_node(&mut tree, Some(root));
    let alert = box_node(&mut tree, Some(root));
    for (id, role, live, label) in [
        (status, R::Status, LiveRegion::Polite, "Opening project"),
        (alert, R::Alert, LiveRegion::Assertive, "Connection lost"),
    ] {
        tree.set_semantics(
            id,
            Some(SemanticsNode::new(role).with(|sem| {
                sem.live = Some(live);
                sem.label = Some(label.into());
            })),
        );
    }
    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    assert_eq!(node(&initial, access_id(list)).size_of_set(), Some(200));
    let option = node(&initial, access_id(item));
    assert_eq!(option.position_in_set(), Some(142));
    assert_eq!(option.size_of_set(), None);
    let combo_node = node(&initial, access_id(combo));
    assert_eq!(combo_node.role(), Role::ComboBox);
    assert_eq!(combo_node.has_popup(), Some(accesskit::HasPopup::Listbox));
    assert_eq!(
        combo_node.orientation(),
        Some(accesskit::Orientation::Vertical)
    );
    assert_eq!(combo_node.placeholder(), Some("Choose a project"));
    assert_eq!(combo_node.invalid(), Some(accesskit::Invalid::True));
    assert_eq!(combo_node.active_descendant(), Some(access_id(item)));
    for (id, role) in roles {
        let node = node(&initial, access_id(id));
        assert_eq!(node.role(), role);
        if matches!(role, Role::Switch | Role::RadioButton) {
            assert_eq!(node.toggled(), Some(Toggled::False));
        }
    }
    for (id, role, live) in [
        (status, Role::Status, accesskit::Live::Polite),
        (alert, Role::Alert, accesskit::Live::Assertive),
    ] {
        let node = node(&initial, access_id(id));
        assert_eq!(node.role(), role);
        assert_eq!(node.live(), Some(live));
    }

    tree.set_semantics(
        item,
        Some(SemanticsNode::new(R::Option).with(|sem| sem.position_in_set = Some(0))),
    );
    tree.set_semantics(
        status,
        Some(SemanticsNode::new(R::Status).with(|sem| {
            sem.label = Some("Project opened".into());
            sem.live = Some(LiveRegion::Polite);
        })),
    );
    let delta = projection.update(&mut tree, root);
    assert_eq!(delta.nodes.len(), 2);
    assert_eq!(node(&delta, access_id(item)).position_in_set(), None);
    let status = node(&delta, access_id(status));
    assert_eq!(status.label(), Some("Project opened"));
    assert_eq!(status.live(), Some(accesskit::Live::Polite));
}

#[test]
fn collection_members_inherit_counts_from_their_nearest_container() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    let table = box_node(&mut tree, Some(root));
    let row = box_node(&mut tree, Some(table));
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
        tree.set_semantics(
            id,
            Some(SemanticsNode::new(role).with(|sem| {
                sem.position_in_set = position;
                sem.size_of_set = count;
            })),
        );
    }

    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    let mut consumer = Tree::new(initial, true);
    let check = |consumer: &Tree, rows, columns, items| {
        let get = |id| {
            consumer
                .state()
                .node_by_tree_local_id(access_id(id), TreeId::ROOT)
                .unwrap()
        };
        assert_eq!(get(table).data().row_count(), Some(rows));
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
    check(&consumer, 12, 4, 200);

    for (id, size) in [(table, 13), (row, 6), (list, 250)] {
        let sem = tree.authored_semantics(id).unwrap().clone();
        tree.set_semantics(id, Some(sem.with(|sem| sem.size_of_set = Some(size))));
    }
    let delta = projection.update(&mut tree, root);
    assert!(
        delta
            .nodes
            .iter()
            .all(|(id, _)| ![cell, item].map(access_id).contains(id))
    );
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    check(&consumer, 13, 6, 250);
}

#[test]
fn native_and_grafted_focus_follow_window_activation() {
    for tree_id in [TreeId::ROOT, TreeId(Uuid::from_u128(1))] {
        let mut tree = UiTree::new();
        let root = box_node(&mut tree, None);
        let target = box_node(&mut tree, Some(root));
        tree.style_mut(target, |style| style.focusable = true)
            .unwrap();
        assert!(tree.set_focus_in(root, target));
        let _ = tree.dispatch_input(root, InputEvent::WindowFocus(false));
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
            let _ = tree.dispatch_input(root, InputEvent::WindowFocus(active));
            let updates = projection.updates(&mut tree, root);
            let focus = if active { access_id(target) } else { ROOT };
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
    }
}

#[test]
fn scroll_routes_in_logical_pixels_and_preserves_descendant_projections() {
    let mut tree = UiTree::new();
    let root = box_node(&mut tree, None);
    tree.style_mut(root, |style| {
        style.width = Length::Px(100.0);
        style.height = Length::Px(50.0);
        style.direction = LayoutDirection::Rtl;
        style.overflow_x = Overflow::Scroll;
        style.overflow_y = Overflow::Scroll;
    })
    .unwrap();
    let content = box_node(&mut tree, Some(root));
    tree.style_mut(content, |style| {
        style.width = Length::Px(300.0);
        style.height = Length::Px(300.0);
        style.flex_shrink = 0.0;
    })
    .unwrap();
    let item = box_node(&mut tree, Some(content));
    tree.style_mut(item, |style| {
        style.position = Position::Absolute;
        style.inset.right = Some(Length::Px(0.0));
        style.inset.top = Length::Px(160.0);
        style.width = Length::Px(40.0);
        style.height = Length::Px(20.0);
    })
    .unwrap();
    let solve = |tree: &mut UiTree| {
        layout_tree(
            tree,
            ViewportMetrics::new((400.0, 400.0)),
            |_, _, _, _, _| Size::ZERO,
        );
    };
    solve(&mut tree);
    let mut projection = Projection::new(TreeId::ROOT);
    let initial = projection.update(&mut tree, root);
    let scroller = node(&initial, access_id(root));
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
        assert!(node(&initial, access_id(*id)).supports_action(*action));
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
        let scroller = node(&delta, access_id(root));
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
                .node_by_tree_local_id(access_id(item), TreeId::ROOT)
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

    tree.style_mut(content, |style| style.height = Length::Px(350.0))
        .unwrap();
    solve(&mut tree);
    let resized = projection.update(&mut tree, root);
    assert_eq!(node(&resized, access_id(root)).scroll_y_max(), Some(300.0));
    assert_eq!(node(&resized, access_id(root)).scroll_y(), Some(250.0));
    assert!(
        !resized
            .nodes
            .iter()
            .any(|(id, _)| [transform, contents, access_id(item)].contains(id))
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
    tree.style_mut(anchor, |style| style.focusable = true)
        .unwrap();
    tree.set_bounds(surface, Rect::new(0.0, 0.0, 100.0, 90.0));
    tree.set_bounds(anchor, Rect::new(10.0, 10.0, 50.0, 20.0));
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
        assert!(node(&initial, access_id(anchor)).supports_action(action));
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
    assert!(node(&local, access_id(surface)).supports_action(Action::ShowContextMenu));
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
        matches!(tree.take_actions().as_slice(), [UiAction::Trigger {
        source, action: ActionId(2), source_kind: ChangeSource::Programmatic,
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
    assert_eq!(opened.focus, access_id(anchor));
    assert_eq!(
        node(&opened, ROOT).children(),
        [surface, tooltip].map(access_id)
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
    assert_eq!(node(&hidden, ROOT).children(), [access_id(surface)]);

    assert!(tree.remove_subtree(anchor));
    assert_eq!(
        projection.act(&mut tree, anchor, Action::ShowTooltip, None),
        ActionResult::Ignored
    );
}
