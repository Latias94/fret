use std::{ops::Range, time::Duration};

use accesskit::{Action, ActionRequest, Live, NodeId as AccessId, TreeId as AccessTreeId};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    A11yFrame, Accessibility, ActionResult, GraftTarget, VirtualItem, VirtualViewport,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, EventKind, NodeKind, NodeStyle, PointerButton, PointerId,
    SeatId, UiAction, UiTree,
    input::{
        DragKindId, DragPayload, DropTarget, DropZone, DropZones, PointerCapture, PointerPhase,
    },
    layout::{FlexDirection, LayoutPass, ViewportMetrics},
    semantics::{SemanticsNode, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, VirtualRowPool, parse_blueprint};

#[derive(Default)]
struct Changes {
    added: Vec<AccessId>,
    removed: Vec<AccessId>,
}

impl TreeChangeHandler for Changes {
    fn node_added(&mut self, node: &NodeRef) {
        self.added.push(node.locate().0);
    }

    fn node_removed(&mut self, node: &NodeRef) {
        self.removed.push(node.locate().0);
    }

    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}

    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[test]
fn scrolling_ten_thousand_rows_reuses_mounts_and_retires_the_recycled_identity() {
    const ROWS: usize = 10_000;
    const SLOTS: usize = 32;
    let module = parse_blueprint(
        r#"
        @fret(1)
        action choose() = "choose"
        export component Row() {
            state title: String = ""
            row(role: .row, h: 20px) {
                text_input(value <=> title using .blur) {
                    on click => emit choose()
                }
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Column),
    );
    let mut pool = VirtualRowPool::new(module, "Row", SLOTS, ["title"]);
    let data: Vec<_> = (0..ROWS)
        .map(|index| [UiValue::Str(format!("Row {index}").into())])
        .collect();
    let window = |offset: usize| (offset..offset + SLOTS).map(|index| (index, &data[index][..]));
    pool.reconcile(&mut tree, &mut store, root, window(0))
        .unwrap();
    let warmed = tree.len();
    let retained: Vec<_> = (0..SLOTS)
        .map(|index| {
            (
                pool.row_mount(&index).unwrap().root_instance(),
                pool.row_mount(&index).unwrap().root(),
                pool.row_path(&index, "title").unwrap(),
            )
        })
        .collect();
    let (instance, mount_root, path) = retained[0];
    let row = tree.children(mount_root)[0];
    let input = tree.children(row)[0];
    let old_token = pool.slot_token(&0).unwrap();
    let mut owner_semantics = SemanticsNode::new(SemanticsRole::ListBox);
    owner_semantics.active_descendant = Some(input);
    tree.node_mut(root)
        .unwrap()
        .set_semantics(Some(owner_semantics))
        .unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let target = GraftTarget {
        tree_id: AccessTreeId::ROOT,
        scale: 1.0,
    };
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let viewport = ViewportMetrics::new([250.0, 800.0]);
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    assert!(tree.set_focus_in(root, input));
    assert!(tree.paste_text(root, " uncommitted", ChangeSource::Keyboard));
    assert!(tree.is_text_editing(input));
    assert!(
        tree.text_edit(input)
            .unwrap()
            .draft()
            .contains("uncommitted")
    );
    assert_eq!(store.get(path), Some(&data[0][0]));
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: input,
        pointer_lock: false,
        cancel_on_escape: true,
    }));
    let old_context = tree
        .capture_command_context(root, SeatId::PRIMARY, Some(input))
        .unwrap();
    tree.emit_path_edit(
        input,
        path,
        EditMode::Absolute(UiValue::Str("late write".into())),
        EditPhase::Commit,
        ChangeSource::Keyboard,
    );
    let queued = tree.pending_actions().last().unwrap().clone();
    let deferred = pool.guard_action(&tree, &store, queued).unwrap();
    assert!(tree.trigger(input, &EventKind::Click, ChangeSource::Programmatic));

    let [initial]: [_; 1] = bridge
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(initial, true);
    let old_access_id = bridge.published_id(input).unwrap();
    let stale_request = ActionRequest {
        action: Action::Click,
        target_tree: AccessTreeId::ROOT,
        target_node: old_access_id,
        data: None,
    };

    pool.reconcile(&mut tree, &mut store, root, window(1))
        .unwrap();
    assert_eq!(pool.row_mount(&SLOTS).unwrap().root_instance(), instance);
    assert_eq!(pool.row_mount(&SLOTS).unwrap().root(), mount_root);
    assert_eq!(pool.row_path(&SLOTS, "title"), Some(path));
    assert!(!tree.is_text_editing(input));
    assert_ne!(tree.focused(), Some(input));
    assert_eq!(tree.pointer_capture(PointerId::Mouse), None);
    assert!(!old_context.is_valid_in(&tree));
    assert_eq!(
        tree.authored_semantics(root).unwrap().active_descendant,
        None
    );
    assert!(!pool.accepts_slot_token(old_token));
    assert!(pool.validate_action(&tree, deferred).is_none());
    assert!(!pool.set_guarded(&tree, &mut store, old_token, path, "late write".into()));
    assert!(
        !store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().iter().any(|action| matches!(
            action,
            UiAction::Trigger { source, .. } | UiAction::SetPath { source, .. } if *source == input
        ))
    );
    assert_eq!(store.get(path), Some(&data[SLOTS][0]));
    assert_eq!(
        tree.kind(input),
        Some(&NodeKind::Text(format!("Row {SLOTS}").into()))
    );

    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    assert_eq!(
        bridge.action(&mut tree, stale_request),
        ActionResult::Ignored
    );
    let mut changes = Changes::default();
    for update in bridge.update(&tree, root, &mut text, target) {
        assert!(update.tree.is_none());
        consumer.update_and_process_changes(update, &mut changes);
    }
    let fresh = bridge.published_id(input).unwrap();
    assert_ne!(old_access_id, fresh);
    assert!(changes.removed.contains(&old_access_id));
    assert!(changes.added.contains(&fresh));
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(old_access_id, AccessTreeId::ROOT)
            .is_none()
    );

    let mut removals = tree.removal_cursor();
    for offset in 2..=ROWS - SLOTS {
        pool.reconcile(&mut tree, &mut store, root, window(offset))
            .unwrap();
        assert_eq!(pool.resident_slots(), SLOTS);
        assert_eq!(tree.len(), warmed);
        let index = offset + SLOTS - 1;
        let (instance, node, path) = retained[index % SLOTS];
        assert_eq!(pool.row_mount(&index).unwrap().root_instance(), instance);
        assert_eq!(pool.row_mount(&index).unwrap().root(), node);
        assert_eq!(pool.row_path(&index, "title"), Some(path));
        assert_eq!(store.get(path), Some(&data[index][0]));
    }
    assert_eq!(tree.drain_removals(&mut removals).unwrap().count(), 0);
}

#[test]
fn virtual_row_live_regions_announce_only_visible_status_changes() {
    let module = parse_blueprint(
        r#"@fret(1)
export component Row() {
    state progress: String = ""
    state error: String = ""
    row(role: .row, h: 20px) {
        col(role: .status, aria_live: .polite) { text(progress) }
        text(error, role: .alert, aria_live: .assertive)
    }
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 2, ["progress", "error"]);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut text = TextLayoutCache::new();
    let mut data = [
        ["Queued".into(), "No error".into()],
        ["Downloading".into(), "No error".into()],
        ["Checking".into(), "No error".into()],
        ["Connecting".into(), "Offline".into()],
    ];
    let mut publish = |visible: Range<usize>, data: &[[UiValue; 2]; 4], ms| {
        pool.reconcile_authoritative(
            &mut tree,
            &mut store,
            root,
            visible.clone().map(|index| (index, &data[index][..])),
        )
        .unwrap();
        let row = tree.children(pool.row_mount(&visible.start).unwrap().root())[0];
        let [status, alert] = tree.children(row).try_into().unwrap();
        assert!(tree.authored_semantics(status).unwrap().live.is_some());
        assert!(tree.authored_semantics(alert).unwrap().live.is_some());
        assert_eq!(
            tree.text_content(alert).unwrap().as_str(),
            data[visible.start][1].as_str().unwrap()
        );
        tree.layout(LayoutPass::new(ViewportMetrics::new([250.0, 80.0])).with_text(&mut text, 1.0));
        bridge.set_virtual_viewport(
            &tree,
            VirtualViewport {
                container: root,
                total_count: data.len(),
                visible,
                fixed_nodes: &[],
                a11y_focused_item: None,
            },
            |index| {
                Some(VirtualItem {
                    key: index.to_string().into(),
                    node: pool
                        .row_mount(&index)
                        .map(|mount| tree.children(mount.root())[0]),
                })
            },
        );
        let updates = bridge.update_with_dt(
            &tree,
            root,
            &mut text,
            GraftTarget {
                tree_id: AccessTreeId::ROOT,
                scale: 1.0,
            },
            A11yFrame {
                dt: Duration::from_millis(ms),
                ..Default::default()
            },
        );
        updates
            .iter()
            .flat_map(|update| &update.nodes)
            .filter_map(|(_, node)| {
                node.live()
                    .filter(|live| *live != Live::Off)
                    .map(|live| (node.label().unwrap().to_owned(), live))
            })
            .collect::<Vec<_>>()
    };
    assert!(publish(0..2, &data, 0).is_empty());
    assert!(publish(1..3, &data, 1500).is_empty());
    data[1] = ["Retry scheduled".into(), "Failed".into()];
    assert!(publish(1..3, &data, 0).is_empty());
    assert_eq!(
        publish(1..3, &data, 400),
        [("Failed".into(), Live::Assertive)]
    );
    assert_eq!(
        publish(1..3, &data, 600),
        [("Retry scheduled".into(), Live::Polite)]
    );
    assert!(publish(1..3, &data, 1000).is_empty());

    data[1][0] = "Retrying".into();
    assert!(publish(1..3, &data, 0).is_empty());
    assert!(publish(2..4, &data, 1000).is_empty());
    assert!(publish(1..3, &data, 1000).is_empty());
}

#[test]
fn recycling_either_endpoint_cancels_the_drag_and_rejects_a_deferred_drop() {
    let module = parse_blueprint(
        r#"
@fret(1)
export component Row() {
    row(h: 32px, w: 100px, hit: .opaque)
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    for recycle_source in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Column),
        );
        let mut pool = VirtualRowPool::new(module.clone(), "Row", 2, [] as [&str; 0]);
        pool.reconcile(&mut tree, &mut store, root, [(0, &[][..]), (1, &[][..])])
            .unwrap();
        let row = |key| tree.children(pool.row_mount(&key).unwrap().root())[0];
        let [source, target] = if recycle_source {
            [row(0), row(1)]
        } else {
            [row(1), row(0)]
        };
        let kind = DragKindId(7);
        let payload = DragPayload::new(kind, 42);
        tree.set_drag_source(source, Some(payload.clone()));
        tree.set_drop_target(
            target,
            Some(DropTarget {
                accepts: [kind].into_iter().collect(),
                zones: DropZones::Inside,
                allow_ui_descendant: false,
            }),
        );
        let viewport = ViewportMetrics::new([120.0, 100.0]);
        tree.layout(LayoutPass::new(viewport));
        let source_y = tree.bounds(source).unwrap().y + 5.0;
        let target_y = tree.bounds(target).unwrap().y + 5.0;
        let start_drag = |tree: &mut UiTree| {
            for (phase, at) in [
                (PointerPhase::Down(PointerButton::Primary), [5.0, source_y]),
                (PointerPhase::Move([14.0, 0.0]), [19.0, source_y]),
                (
                    PointerPhase::Move([0.0, target_y - source_y]),
                    [19.0, target_y],
                ),
            ] {
                let _ = tree.dispatch(root, phase.at(PointerId::Mouse, at), Default::default());
            }
            assert!(tree.drag_session().is_some());
            assert_eq!(tree.drag_over(), Some((target, DropZone::Inside)));
        };
        let release =
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [19.0, target_y]);
        start_drag(&mut tree);
        assert!(
            tree.dispatch(root, release.clone(), Default::default())
                .consumed
        );
        let completed = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let action = completed.into_iter().find(|action| matches!(action,
            UiAction::DragDrop { source: Some(from), target: to, .. } if (*from, *to) == (source, target)
        )).unwrap();
        let deferred = pool.guard_action(&tree, &store, action.clone()).unwrap();
        assert_eq!(pool.validate_action(&tree, deferred.clone()), Some(action));

        start_drag(&mut tree);
        pool.reconcile(&mut tree, &mut store, root, [(2, &[][..]), (1, &[][..])])
            .unwrap();
        assert!(tree.drag_session().is_none());
        assert_eq!(tree.drag_over(), None);
        assert!(pool.validate_action(&tree, deferred).is_none());
        assert!(tree.dispatch(root, release, Default::default()).consumed);
        assert_eq!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>(),
            [UiAction::DragCancel {
                source,
                payload,
                source_kind: ChangeSource::Mouse,
                surface: tree.surface_origin(root),
            }]
        );
    }
}

#[test]
fn a_receiving_pool_cannot_stamp_a_delivered_drag_end_for_a_recycled_row() {
    let module = parse_blueprint(
        r#"@fret(1)
export component Row() {
    row
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut receiver = UiTree::new();
    let mut store = DataStore::new();
    let receiver_root = receiver.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 1, [] as [&str; 0]);
    pool.reconcile(&mut receiver, &mut store, receiver_root, [(0, &[][..])])
        .unwrap();
    let target = receiver.children(pool.row_mount(&0).unwrap().root())[0];

    let mut origin = UiTree::new();
    let source = origin.spawn(NodeKind::Box, NodeStyle::default());
    origin
        .node_mut(source)
        .unwrap()
        .set_bounds(fret_render::Rect::new(0.0, 0.0, 100.0, 70.0))
        .unwrap();
    origin.set_drag_source(source, Some(DragPayload::new(DragKindId(7), 42)));
    for (phase, point) in [
        (PointerPhase::Down(PointerButton::Primary), [5.0, 5.0]),
        (PointerPhase::Move([15.0, 0.0]), [20.0, 5.0]),
    ] {
        assert!(
            origin
                .dispatch(
                    source,
                    phase.at(PointerId::Mouse, point),
                    Default::default()
                )
                .consumed
        );
    }
    origin.take_drag_session().unwrap().complete(
        receiver
            .capture_drop_destination(receiver_root, target, DropZone::Inside)
            .unwrap(),
    );
    let [action]: [_; 1] = origin
        .drain_actions()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(matches!(&action, UiAction::DragEnd { destination, .. }
        if destination.target == target && destination.is_valid_in(&receiver)));
    let guarded = pool
        .guard_action(&receiver, &store, action.clone())
        .unwrap();
    assert_eq!(
        pool.validate_action(&receiver, guarded.clone()),
        Some(action.clone())
    );

    pool.reconcile(&mut receiver, &mut store, receiver_root, [(1, &[][..])])
        .unwrap();
    assert_eq!(
        receiver.children(pool.row_mount(&1).unwrap().root()),
        [target]
    );
    assert!(pool.validate_action(&receiver, guarded).is_none());
    assert!(pool.guard_action(&receiver, &store, action).is_none());
}
