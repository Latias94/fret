use std::{collections::HashMap, ops::Range, time::Duration};

use accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId as AccessId, Role, TreeId, TreeUpdate,
};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    A11yFrame, A11yScrollFrame, A11yValueUpdate, Accessibility, ActionResult, GraftTarget,
    VirtualItem, VirtualViewport,
};
use fret_base::{SizeModel, VirtualAxis};
use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, UiTree, Utf16Range,
    layout::{FlexDirection, LayoutPass, Length, Overflow, Position, ViewportMetrics},
    semantics::{
        ControlSemantics, LiveRegion, SemanticsFlags, SemanticsNode, SemanticsNumeric,
        SemanticsRole,
    },
    text::{TextEditConfig, TextLayoutCache},
};

const WINDOW: GraftTarget = GraftTarget {
    tree_id: TreeId::ROOT,
    scale: 1.0,
};
const ROWS: usize = 100_000;
const ROW_HEIGHT: f32 = 20.0;

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[derive(Default)]
struct Consumer(Option<Tree>);

impl Consumer {
    fn apply(&mut self, updates: Vec<TreeUpdate>) {
        for update in updates {
            let (focus, tree_id) = (update.focus, update.tree_id);
            if let Some(tree) = &mut self.0 {
                tree.update_and_process_changes(update, &mut IgnoreChanges);
            } else {
                self.0 = Some(Tree::new(update, true));
            }
            assert!(
                self.tree()
                    .state()
                    .node_by_tree_local_id(focus, tree_id)
                    .is_some()
            );
        }
    }

    fn tree(&self) -> &Tree {
        self.0.as_ref().unwrap()
    }

    fn node(&self, id: AccessId) -> NodeRef<'_> {
        self.tree()
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
            .unwrap()
    }
}

// Independently initialized snapshots have freshly allocated IDs. Compare every node payload,
// including relations, text run properties and local transforms, in preorder coordinates.
fn snapshot(consumer: &Consumer) -> (usize, Vec<Node>) {
    fn walk<'a>(node: NodeRef<'a>, nodes: &mut Vec<NodeRef<'a>>) {
        if node.data().is_live_atomic() && matches!(node.role(), Role::Status | Role::Alert) {
            // Transient announcements are checked separately. New subscribers start without them.
            return;
        }
        nodes.push(node);
        for child in node.children() {
            walk(child, nodes);
        }
    }

    let state = consumer.tree().state();
    let mut nodes = Vec::new();
    walk(state.root(), &mut nodes);
    let order: HashMap<_, _> = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.locate().0, AccessId(index as u64)))
        .collect();
    let focus = order[&state.focus().unwrap().locate().0].0 as usize;
    let normalized = nodes
        .iter()
        .map(|node| {
            let mut data = node.data().clone();
            data.set_children(
                data.children()
                    .iter()
                    .filter_map(|child| order.get(child).copied())
                    .collect::<Vec<_>>(),
            );
            let map = |ids: &[AccessId]| ids.iter().map(|id| order[id]).collect::<Vec<_>>();
            for (ids, set) in [
                (
                    node.data().labelled_by(),
                    Node::set_labelled_by as fn(&mut Node, Vec<AccessId>),
                ),
                (node.data().described_by(), Node::set_described_by),
                (node.data().controls(), Node::set_controls),
                (node.data().owns(), Node::set_owns),
            ] {
                if !ids.is_empty() {
                    set(&mut data, map(ids));
                }
            }
            for (id, set) in [
                (
                    data.active_descendant(),
                    Node::set_active_descendant as fn(&mut Node, AccessId),
                ),
                (data.error_message(), Node::set_error_message),
                (data.previous_on_line(), Node::set_previous_on_line),
                (data.next_on_line(), Node::set_next_on_line),
            ] {
                if let Some(id) = id {
                    set(&mut data, order[&id]);
                }
            }
            if let Some(selection) = data.text_selection() {
                let mut selection = *selection;
                selection.anchor.node = order[&selection.anchor.node];
                selection.focus.node = order[&selection.focus.node];
                data.set_text_selection(selection);
            }
            data
        })
        .collect();
    (focus, normalized)
}

fn active_bridge() -> Accessibility {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    bridge
}

fn fresh(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    stage: impl FnOnce(&mut Accessibility),
) -> Consumer {
    let mut bridge = active_bridge();
    stage(&mut bridge);
    let mut consumer = Consumer::default();
    consumer.apply(bridge.update(tree, root, text, WINDOW));
    consumer
}

fn set_semantics(tree: &mut UiTree, id: NodeId, node: SemanticsNode) {
    tree.node_mut(id)
        .unwrap()
        .set_semantics(Some(node))
        .unwrap();
}

fn install_window(
    bridge: &mut Accessibility,
    tree: &UiTree,
    container: NodeId,
    visible: Range<usize>,
    slots: &[NodeId],
    fixed_nodes: &[NodeId],
    pinned: Option<usize>,
) {
    let first = visible.start;
    let item = |index: usize| VirtualItem {
        key: index.to_string().into(),
        node: index.checked_sub(first).and_then(|i| slots.get(i)).copied(),
    };
    bridge.set_virtual_viewport(
        tree,
        VirtualViewport {
            container,
            total_count: ROWS,
            visible,
            fixed_nodes,
            a11y_focused_item: pinned.map(|index| (index, item(index))),
        },
        |index| Some(item(index)),
    );
}

fn request(id: AccessId, action: Action) -> ActionRequest {
    ActionRequest {
        action,
        target_node: id,
        target_tree: TreeId::ROOT,
        data: None,
    }
}

#[test]
fn native_scroll_factory_retries_due_work_and_keeps_discrete_updates_urgent() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let viewport = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(150.0);
                style.height = Length::Px(40.0);
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    tree.spawn_child(
        viewport,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(200.0);
            style.flex_shrink = 0.0;
        }),
    )
    .unwrap();
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([150.0, 40.0])).with_text(&mut text, 1.0));
    let mut bridge = active_bridge();
    let mut consumer = Consumer::default();
    let mut publish = |bridge: &mut Accessibility,
                       tree: &UiTree,
                       consumer: &mut Consumer,
                       ms,
                       scrolling,
                       accept| {
        let (mut offers, mut deliveries) = (0, 0);
        bridge.update_if_active_with_scroll(
            tree,
            root,
            &mut text,
            WINDOW,
            A11yScrollFrame {
                dt: Duration::from_millis(ms),
                scrolling,
            },
            |produce| {
                offers += 1;
                if accept {
                    deliveries += 1;
                    consumer.apply(vec![produce()]);
                }
            },
        );
        (offers, deliveries)
    };
    let mut scroll =
        |bridge: &mut Accessibility, tree: &UiTree, consumer: &mut Consumer, ms, accept| {
            publish(bridge, tree, consumer, ms, true, accept)
        };
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 0, false), (1, 0));
    assert_eq!(bridge.published_id(viewport), None);
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 0, true), (1, 1));
    let viewport_access = bridge.published_id(viewport).unwrap();
    let offset = |consumer: &Consumer| consumer.node(viewport_access).data().scroll_y();

    for y in [2.0, 4.0, 6.0, 8.0] {
        assert!(tree.set_scroll_offset(viewport, [0.0, y]));
        assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 20, true), (0, 0));
        assert_eq!(offset(&consumer), Some(0.0));
    }
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 19, true), (0, 0));
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 1, false), (1, 0));
    assert_eq!(offset(&consumer), Some(0.0));
    assert_eq!(bridge.next_scroll_update_after(), Some(Duration::ZERO));
    assert!(tree.set_scroll_offset(viewport, [0.0, 9.0]));
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 0, true), (1, 1));
    assert_eq!(offset(&consumer), Some(9.0));
    assert_eq!(bridge.next_scroll_update_after(), None);

    assert!(tree.set_scroll_offset(viewport, [0.0, 12.0]));
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 10, true), (0, 0));
    let button = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_control_semantics(
        button,
        Some(ControlSemantics {
            role: SemanticsRole::Button,
            label: Some("Current control".into()),
            ..Default::default()
        }),
    );
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 1, false), (1, 0));
    assert_eq!(bridge.published_id(button), None);
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 0, true), (1, 1));
    let button_access = bridge.published_id(button).unwrap();
    assert_eq!(
        consumer.node(button_access).data().role(),
        accesskit::Role::Button
    );
    assert_eq!(
        consumer.node(button_access).data().label(),
        Some("Current control")
    );
    assert_eq!(offset(&consumer), Some(9.0));

    assert!(tree.set_focus_in(root, button));
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 1, true), (1, 1));
    assert_eq!(
        consumer.tree().state().focus().unwrap().locate().0,
        button_access
    );
    assert_eq!(offset(&consumer), Some(12.0));
    assert_eq!(bridge.next_scroll_update_after(), None);

    assert!(tree.set_scroll_offset(viewport, [0.0, 15.0]));
    assert_eq!(scroll(&mut bridge, &tree, &mut consumer, 1, true), (0, 0));
    assert_eq!(
        publish(&mut bridge, &tree, &mut consumer, 1, false, false),
        (1, 0)
    );
    assert_eq!(offset(&consumer), Some(12.0));
    assert_eq!(
        publish(&mut bridge, &tree, &mut consumer, 0, false, true),
        (1, 1)
    );
    assert_eq!(offset(&consumer), Some(15.0));
    assert_eq!(
        publish(&mut bridge, &tree, &mut consumer, 1, false, true),
        (0, 0)
    );
}

#[test]
fn virtual_rows_keep_logical_focus_and_ids_across_a_100k_scroll() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(160.0);
            style.height = Length::Px(80.0);
            style.focus_mode = FocusMode::All;
            style.flex_direction = FlexDirection::Column;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    set_semantics(&mut tree, root, SemanticsNode::new(SemanticsRole::ListBox));
    let spacer = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(ROWS as f32 * ROW_HEIGHT);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let [body, sticky] = std::array::from_fn(|_| {
        tree.spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.width = Length::Px(160.0);
                style.height = Length::Px(ROWS as f32 * ROW_HEIGHT);
                style.overflow_y = Overflow::Hidden;
            }),
        )
        .unwrap()
    });
    let unlisted = tree
        .spawn_child(body, NodeKind::Box, NodeStyle::default())
        .unwrap();
    set_semantics(
        &mut tree,
        unlisted,
        SemanticsNode::new(SemanticsRole::Option),
    );
    let caption = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut semantics = SemanticsNode::new(SemanticsRole::Heading);
    semantics.label = Some("Items".into());
    semantics.controls.push(unlisted);
    set_semantics(&mut tree, caption, semantics);
    let fixed_nodes = [spacer, caption];
    let [a, b, c, d] = [body, sticky, body, body].map(|parent| {
        tree.spawn_child(
            parent,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.width = Length::Px(160.0);
                style.height = Length::Px(ROW_HEIGHT);
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap()
    });
    let slots = [a, b, c, d];
    let mut text = TextLayoutCache::new();
    let axis = VirtualAxis::new(ROWS, 1, SizeModel::Uniform(f64::from(ROW_HEIGHT))).unwrap();
    let bind = |tree: &mut UiTree, text: &mut TextLayoutCache, first: usize, slots: [NodeId; 4]| {
        for (index, id) in (first..).zip(slots) {
            tree.retire_occupant(id).unwrap();
            tree.node_mut(id)
                .unwrap()
                .edit_style(|style| {
                    style.inset.top = Length::Px(index as f32 * ROW_HEIGHT);
                })
                .unwrap();
            let mut sem = SemanticsNode::new(SemanticsRole::Option);
            sem.label = Some(format!("Row {}", index + 1).into());
            sem.described_by = Some(caption);
            sem.live = Some(LiveRegion::Polite);
            set_semantics(tree, id, sem);
        }
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 80.0])).with_text(text, 1.0));
        let offset = axis
            .scroll_to_index(first, fret_base::ScrollAlign::Start, 0.0, 80.0)
            .unwrap();
        let _ = tree.set_scroll_offset(root, [0.0, offset as f32]);
        assert_eq!(tree.scroll_offset(root)[1], offset as f32);
    };
    let mut bridge = active_bridge();
    let mut consumer = Consumer::default();
    let publish = |consumer: &mut Consumer,
                   bridge: &mut Accessibility,
                   tree: &UiTree,
                   text: &mut TextLayoutCache,
                   first,
                   order: [NodeId; 4],
                   pinned| {
        let stage = |bridge: &mut Accessibility| {
            install_window(
                bridge,
                tree,
                root,
                first..first + 4,
                &order,
                &fixed_nodes,
                pinned,
            );
        };
        stage(bridge);
        consumer.apply(bridge.update_with_dt(tree, root, text, WINDOW, A11yFrame::default()));
        assert_eq!(
            snapshot(consumer),
            snapshot(&fresh(tree, root, text, stage))
        );
        let owner = consumer.node(bridge.published_id(root).unwrap());
        assert_eq!(owner.data().description(), Some("100000 rows"));
        assert!(snapshot(consumer).1.len() < 40);
        assert_eq!(bridge.published_id(unlisted), None);
        assert!(
            snapshot(consumer)
                .1
                .iter()
                .all(|node| node.live() != Some(accesskit::Live::Polite))
        );
    };

    bind(&mut tree, &mut text, 0, slots);
    assert!(tree.set_focus_in(root, root));
    publish(
        &mut consumer,
        &mut bridge,
        &tree,
        &mut text,
        0,
        slots,
        Some(0),
    );
    let old_a = bridge.published_id(a).unwrap();
    let old_b = bridge.published_id(b).unwrap();

    assert!(tree.set_scroll_offset(root, [0.0, 1.0]));
    let stage = |bridge: &mut Accessibility| {
        install_window(bridge, &tree, root, 0..4, &slots, &fixed_nodes, Some(0));
    };
    stage(&mut bridge);
    let moving = A11yFrame {
        scrolling: true,
        ..Default::default()
    };
    assert!(
        bridge
            .update_with_dt(&tree, root, &mut text, WINDOW, moving)
            .is_empty()
    );
    let updates = bridge.update_with_dt(
        &tree,
        root,
        &mut text,
        WINDOW,
        A11yFrame {
            dt: Duration::from_millis(100),
            ..moving
        },
    );
    assert_eq!(updates[0].nodes.len(), 2);
    consumer.apply(updates);
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, stage))
    );

    let swapped = [b, a, c, d];
    bind(&mut tree, &mut text, 0, swapped);
    assert_eq!(
        bridge.action(&mut tree, request(old_a, Action::Focus)),
        ActionResult::Ignored
    );
    publish(
        &mut consumer,
        &mut bridge,
        &tree,
        &mut text,
        0,
        swapped,
        Some(0),
    );
    assert_eq!(bridge.published_id(b), Some(old_a));
    assert_eq!(bridge.published_id(a), Some(old_b));

    for first in (100..ROWS - 4).step_by(997).chain([ROWS - 4]) {
        bind(&mut tree, &mut text, first, slots);
        publish(
            &mut consumer,
            &mut bridge,
            &tree,
            &mut text,
            first,
            slots,
            Some(0),
        );
    }

    assert_eq!(consumer.tree().state().focus().unwrap().locate().0, old_a);
    assert_eq!(consumer.node(old_a).data().label(), Some("Row 1"));
    assert!(
        consumer
            .tree()
            .state()
            .node_by_tree_local_id(old_b, TreeId::ROOT)
            .is_none()
    );
    let sentinel_index = ROWS - 4 - 12;
    let container = consumer.node(bridge.published_id(root).unwrap());
    let sentinel = container
        .children()
        .next()
        .unwrap()
        .children()
        .next()
        .unwrap()
        .children()
        .find(|node| node.data().position_in_set() == Some(sentinel_index))
        .unwrap()
        .locate()
        .0;
    let mut reveal_index = None;
    for action in [Action::Focus, Action::ScrollIntoView] {
        let ActionResult::RevealVirtual(reveal) =
            bridge.action(&mut tree, request(sentinel, action))
        else {
            panic!("an overscan target must ask the collection to reveal its key");
        };
        assert_eq!(reveal.container, root);
        assert_eq!(reveal.action, action);
        let index = bridge
            .virtual_reveal_key(&tree, reveal)
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(index, sentinel_index);
        reveal_index = Some(index);
    }

    let reveal_index = reveal_index.unwrap();
    bind(&mut tree, &mut text, reveal_index, slots);
    assert!(tree.set_accessibility_focus(root, a));
    publish(
        &mut consumer,
        &mut bridge,
        &tree,
        &mut text,
        reveal_index,
        slots,
        Some(0),
    );
    assert_eq!(bridge.published_id(a), Some(sentinel));
    assert_eq!(
        consumer.tree().state().focus().unwrap().locate().0,
        sentinel
    );

    bind(&mut tree, &mut text, 0, slots);
    assert!(tree.set_focus_in(root, root));
    publish(
        &mut consumer,
        &mut bridge,
        &tree,
        &mut text,
        0,
        slots,
        Some(0),
    );
    assert_eq!(
        bridge.action(&mut tree, request(sentinel, Action::ScrollIntoView)),
        ActionResult::Ignored
    );
    assert_eq!(bridge.published_id(a), Some(old_a));
    assert_ne!(bridge.published_id(b), Some(old_b));

    let mut private = tree.authored_semantics(a).unwrap().clone();
    private.flags.insert(SemanticsFlags::SECRET);
    set_semantics(&mut tree, a, private);
    assert_eq!(
        bridge.action(&mut tree, request(old_a, Action::Focus)),
        ActionResult::Ignored
    );
    consumer.apply(bridge.update_with_dt(
        &tree,
        root,
        &mut text,
        WINDOW,
        A11yFrame {
            scrolling: true,
            ..Default::default()
        },
    ));
    assert_eq!(bridge.published_id(a), None);
    let stage = |bridge: &mut Accessibility| {
        install_window(bridge, &tree, root, 0..4, &slots, &fixed_nodes, Some(0));
    };
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, stage))
    );
}

#[test]
fn a_large_reported_viewport_never_queries_or_publishes_more_than_500_stubs() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    set_semantics(&mut tree, root, SemanticsNode::new(SemanticsRole::Table));
    let mut bridge = active_bridge();
    let mut text = TextLayoutCache::new();
    let stage = |bridge: &mut Accessibility| {
        let mut lookups = 0;
        bridge.set_virtual_viewport(
            &tree,
            VirtualViewport {
                container: root,
                total_count: ROWS,
                visible: 0..ROWS,
                fixed_nodes: &[],
                a11y_focused_item: Some((
                    ROWS - 1,
                    VirtualItem {
                        key: "last".into(),
                        node: None,
                    },
                )),
            },
            |index| {
                lookups += 1;
                assert!(lookups <= 500);
                Some(VirtualItem {
                    key: index.to_string().into(),
                    node: None,
                })
            },
        );
    };
    stage(&mut bridge);
    let mut consumer = Consumer::default();
    consumer.apply(bridge.update(&tree, root, &mut text, WINDOW));
    let (_, projected) = snapshot(&consumer);
    assert!(
        projected
            .iter()
            .filter(|node| node.role() == Role::Row)
            .count()
            <= 500
    );
    assert!(
        projected
            .iter()
            .any(|node| node.row_index() == Some(ROWS - 1))
    );
    assert_eq!(
        consumer
            .node(bridge.published_id(root).unwrap())
            .data()
            .row_count(),
        Some(ROWS)
    );
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, stage))
    );
}

#[test]
fn scroll_batches_update_one_transform_and_no_text_runs_then_flush_on_settle() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(150.0);
            style.height = Length::Px(40.0);
            style.flex_direction = FlexDirection::Column;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let row = tree
        .spawn_child(
            root,
            NodeKind::Text("Readable text".into()),
            NodeStyle::default().with(|style| {
                style.height = Length::Px(200.0);
                style.flex_shrink = 0.0;
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_text_input(row, Some(TextEditConfig::default()));
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    tree.layout(LayoutPass::new(ViewportMetrics::new([150.0, 40.0])).with_text(&mut text, 1.0));
    let mut bridge = active_bridge();
    let mut consumer = Consumer::default();
    let tick = |dt, scrolling| A11yFrame {
        dt: Duration::from_millis(dt),
        scrolling,
        ..Default::default()
    };
    consumer.apply(bridge.update_with_dt(&tree, root, &mut text, WINDOW, tick(0, false)));
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, |_| {}))
    );
    let viewport = bridge.published_id(root).unwrap();
    let scroll = consumer.node(viewport).data().children()[0];
    let run = consumer
        .node(bridge.published_id(row).unwrap())
        .data()
        .children()[0];
    let initial = consumer.node(run).bounding_box().unwrap();
    for (offset, dt, scrolling, emitted) in [
        (5.0, 40, true, false),
        (7.0, 59, true, false),
        (9.0, 1, true, true),
        (12.0, 6, true, false),
        (12.0, 0, false, true),
    ] {
        let _ = tree.set_scroll_offset(root, [0.0, offset]);
        let updates = bridge.update_with_dt(&tree, root, &mut text, WINDOW, tick(dt, scrolling));
        if emitted {
            assert_eq!(updates.len(), 1);
            let delta = &updates[0].nodes;
            assert_eq!(delta.len(), 2);
            assert!(
                delta
                    .iter()
                    .all(|(id, node)| node.role() != Role::TextRun
                        && [viewport, scroll].contains(id))
            );
            assert_eq!(
                delta
                    .iter()
                    .filter(|(id, node)| consumer.node(*id).data().transform() != node.transform())
                    .count(),
                1
            );
            consumer.apply(updates);
            assert_eq!(
                consumer.node(run).bounding_box().unwrap().y0,
                initial.y0 - f64::from(offset)
            );
            assert_eq!(
                snapshot(&consumer),
                snapshot(&fresh(&tree, root, &mut text, |_| {}))
            );
        } else {
            assert!(updates.is_empty());
        }
    }

    let editor = bridge.published_id(row).unwrap();
    let select_all = |editor| ActionRequest {
        data: Some(ActionData::SetTextSelection(
            consumer.node(editor).document_range().to_text_selection(),
        )),
        ..request(editor, Action::SetTextSelection)
    };
    let stale = select_all(editor);
    let revision = tree.text_edit(row).unwrap().doc_revision();
    assert!(tree.set_text_selection_utf16(row, [1, 1]));
    assert_ne!(tree.text_edit(row).unwrap().doc_revision(), revision);
    assert_eq!(
        bridge.action(&mut tree, stale.clone()),
        ActionResult::Ignored
    );

    let updates = bridge.update_with_dt(&tree, root, &mut text, WINDOW, tick(1, true));
    assert!(
        updates
            .iter()
            .flat_map(|update| &update.nodes)
            .any(|(_, node)| node.role() == Role::TextRun)
    );
    consumer.apply(updates);
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, |_| {}))
    );
    assert_eq!(bridge.action(&mut tree, stale), ActionResult::Ignored);
    assert!(
        consumer
            .tree()
            .state()
            .node_by_tree_local_id(run, TreeId::ROOT)
            .is_none()
    );
    let editor = bridge.published_id(row).unwrap();
    let current = ActionRequest {
        data: Some(ActionData::SetTextSelection(
            consumer.node(editor).document_range().to_text_selection(),
        )),
        ..request(editor, Action::SetTextSelection)
    };
    assert_eq!(bridge.action(&mut tree, current), ActionResult::Handled);
    assert_eq!(tree.selected_range_utf16(row), Some(Utf16Range::new(0, 13)));
    consumer.apply(bridge.update_with_dt(&tree, root, &mut text, WINDOW, tick(1, false)));
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, |_| {}))
    );
}

#[test]
fn value_lanes_use_focus_threshold_and_exact_edges() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(40.0);
            style.flex_direction = FlexDirection::Column;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    tree.spawn_child(
        root,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(160.0);
            style.flex_shrink = 0.0;
        }),
    )
    .unwrap();
    let value = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    let write = |tree: &mut UiTree, numeric, private| {
        let mut semantics = SemanticsNode::new(SemanticsRole::Meter);
        semantics.numeric = Some(SemanticsNumeric {
            value: numeric,
            min: 0.0,
            max: 100.0,
            step: 1.0,
        });
        semantics.flags.set(SemanticsFlags::SECRET, private);
        set_semantics(tree, value, semantics);
    };
    write(&mut tree, 0.0, false);
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 40.0])).with_text(&mut text, 1.0));
    let mut bridge = active_bridge();
    let mut consumer = Consumer::default();
    let mut publish = |bridge: &mut Accessibility,
                       tree: &UiTree,
                       dt,
                       values: &[(NodeId, A11yValueUpdate)],
                       expect_update| {
        let updates = bridge.update_with_dt(
            tree,
            root,
            &mut text,
            WINDOW,
            A11yFrame {
                dt: Duration::from_millis(dt),
                values,
                ..Default::default()
            },
        );
        assert_eq!(!updates.is_empty(), expect_update);
        consumer.apply(updates);
        if expect_update {
            assert_eq!(
                snapshot(&consumer),
                snapshot(&fresh(tree, root, &mut text, |_| {}))
            );
        }
    };
    publish(&mut bridge, &tree, 0, &[], true);
    write(&mut tree, 1.0, false);
    publish(&mut bridge, &tree, 1000, &[], false);
    assert!(tree.set_focus_in(root, value));
    publish(&mut bridge, &tree, 0, &[], true);
    write(&mut tree, 2.0, false);
    publish(
        &mut bridge,
        &tree,
        249,
        &[(value, A11yValueUpdate::Progress)],
        false,
    );
    publish(&mut bridge, &tree, 1, &[], true);
    write(&mut tree, 7.0, false);
    publish(
        &mut bridge,
        &tree,
        0,
        &[(value, A11yValueUpdate::Progress)],
        true,
    );
    for (pending, exact, edge) in [
        (8.0, 8.125, A11yValueUpdate::Commit),
        (9.0, 8.0, A11yValueUpdate::Cancel),
    ] {
        write(&mut tree, pending, false);
        publish(
            &mut bridge,
            &tree,
            0,
            &[(value, A11yValueUpdate::Progress)],
            false,
        );
        write(&mut tree, exact, false);
        publish(&mut bridge, &tree, 0, &[(value, edge)], true);
    }
    write(&mut tree, 8.25, false);
    publish(
        &mut bridge,
        &tree,
        0,
        &[(value, A11yValueUpdate::Progress)],
        false,
    );
    let viewport = bridge.published_id(root).unwrap();
    let viewport_node = consumer.node(viewport);
    let previous_scroll = viewport_node.data().scroll_y().unwrap();
    let scroll_layer = viewport_node.data().children()[0];
    let previous_transform = *consumer.node(scroll_layer).data().transform().unwrap();
    assert!(tree.set_scroll_offset(root, [0.0, 9.0]));
    let moving = A11yFrame {
        scrolling: true,
        ..Default::default()
    };
    assert!(
        bridge
            .update_with_dt(&tree, root, &mut text, WINDOW, moving)
            .is_empty()
    );

    write(&mut tree, 9.0, true);
    let updates = bridge.update_with_dt(&tree, root, &mut text, WINDOW, moving);
    assert!(!updates.is_empty());
    consumer.apply(updates);
    assert_eq!(
        consumer
            .node(bridge.published_id(value).unwrap())
            .data()
            .numeric_value(),
        None
    );
    assert_eq!(
        consumer.node(viewport).data().scroll_y(),
        Some(previous_scroll)
    );
    let mut expected = snapshot(&fresh(&tree, root, &mut text, |_| {}));
    let viewport_shell = expected
        .1
        .iter_mut()
        .find(|node| node.scroll_y().is_some())
        .unwrap();
    viewport_shell.set_scroll_y(previous_scroll);
    let scroll_transform = viewport_shell.children()[0].0 as usize;
    expected.1[scroll_transform].set_transform(previous_transform);
    assert_eq!(snapshot(&consumer), expected);

    assert!(tree.remove_subtree(value));
    consumer.apply(bridge.update_with_dt(&tree, root, &mut text, WINDOW, A11yFrame::default()));
    assert_eq!(consumer.node(viewport).data().scroll_y(), Some(9.0));
    assert_eq!(
        snapshot(&consumer),
        snapshot(&fresh(&tree, root, &mut text, |_| {}))
    );
}

#[test]
fn live_lane_collapses_to_one_summary_with_independent_surface_clocks() {
    let mut tree = UiTree::new();
    let left = tree.spawn(NodeKind::Box, NodeStyle::default());
    let right = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut l = active_bridge();
    let mut r = active_bridge();
    let mut l_consumer = Consumer::default();
    let mut r_consumer = Consumer::default();
    let mut text = TextLayoutCache::new();
    let mut tick =
        |tree: &UiTree, bridge: &mut Accessibility, consumer: &mut Consumer, root, dt| {
            let updates = bridge.update_with_dt(
                tree,
                root,
                &mut text,
                WINDOW,
                A11yFrame {
                    dt: Duration::from_millis(dt),
                    ..Default::default()
                },
            );
            let messages = updates
                .iter()
                .flat_map(|update| &update.nodes)
                .filter(|(_, node)| node.is_live_atomic())
                .map(|(_, node)| {
                    assert!(node.bounds().is_none());
                    (node.label().unwrap().to_owned(), node.live().unwrap())
                })
                .collect::<Vec<_>>();
            assert!(messages.len() <= 1);
            consumer.apply(updates);
            assert_eq!(
                snapshot(consumer),
                snapshot(&fresh(tree, root, &mut text, |_| {}))
            );
            messages
        };
    assert!(tick(&tree, &mut l, &mut l_consumer, left, 0).is_empty());
    assert!(tick(&tree, &mut r, &mut r_consumer, right, 0).is_empty());
    tree.announce(left, "First", LiveRegion::Polite);
    tree.announce(right, "Failed", LiveRegion::Assertive);
    assert!(tick(&tree, &mut l, &mut l_consumer, left, 0).is_empty());
    assert!(tick(&tree, &mut r, &mut r_consumer, right, 0).is_empty());
    tree.announce(left, "Latest", LiveRegion::Polite);
    assert!(tick(&tree, &mut l, &mut l_consumer, left, 999).is_empty());
    assert!(tick(&tree, &mut r, &mut r_consumer, right, 399).is_empty());
    assert_eq!(
        tick(&tree, &mut r, &mut r_consumer, right, 1),
        [("Failed".into(), accesskit::Live::Assertive)]
    );
    assert_eq!(
        tick(&tree, &mut l, &mut l_consumer, left, 1),
        [("Latest".into(), accesskit::Live::Polite)]
    );

    tree.announce(left, "Revoked", LiveRegion::Polite);
    assert!(tick(&tree, &mut l, &mut l_consumer, left, 0).is_empty());
    let mut private = SemanticsNode::new(SemanticsRole::Box);
    private.flags = SemanticsFlags::SECRET;
    set_semantics(&mut tree, left, private);
    assert!(tick(&tree, &mut l, &mut l_consumer, left, 1000).is_empty());
}
