use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, CommitPolicy, DirtyFlags, EditMode, EditPhase,
    InputEvent, NodeKind, NodeStyle, PointerButton, PointerId, SeatId, UiAction, UiTree, ValueEdit,
    WriteBinding,
    behaviors::{Layer, LayerKind},
    input::PointerCapture,
    layout::{Direction, Display, Length, SafeEdge},
};

#[test]
fn set_path_json_requires_an_explicit_change_reason() {
    let mut tree = UiTree::new();
    let source = tree.spawn(NodeKind::Box, NodeStyle::default());
    let action = UiAction::SetPath {
        source,
        surface: tree.surface_origin(source),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        path: fret_core::PathId(1),
        channel: None,
        mode: EditMode::Absolute(UiValue::Bool(true)),
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Keyboard,
        reason: fret_core::ChangeReason::StepKey,
    };
    let mut legacy = serde_json::to_value(&action).unwrap();
    assert_eq!(
        serde_json::from_value::<UiAction>(legacy.clone()).unwrap(),
        action
    );
    assert!(
        legacy["SetPath"]
            .as_object_mut()
            .unwrap()
            .remove("reason")
            .is_some()
    );
    let error = serde_json::from_value::<UiAction>(legacy).unwrap_err();
    assert!(error.to_string().contains("missing field `reason`"));
}
use fret_data::{
    DataStore, MountId, PathId, PathOrigin, PathPrivacy, UiValue, ValueKey, ValueKind,
    expr::CompiledExpr,
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
    store::{
        BindingExpr, BindingSubscriber, FlushStats, InspectedValue, InspectionWriteError,
        StoreError,
    },
};
use fret_render::Color;

#[test]
fn diamond_settles_once_before_structural_reads() {
    let mut store = DataStore::new();
    let [sum, left, right, intermediate, source] =
        ["sum", "left", "right", "intermediate", "source"].map(|p| store.path(p));
    let add = CompiledExpr::compile_expr("left + right", |path| store.path(path)).unwrap();
    let direct = CompiledExpr::Direct(source);
    store
        .replace_computed([
            (sum, Some(add)),
            (left, Some(direct.clone())),
            (right, Some(CompiledExpr::Direct(intermediate))),
            (intermediate, Some(direct)),
        ])
        .unwrap();
    let mut tree = UiTree::new();
    let _ = store.set(source, UiValue::I64(1));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 4);
    let _ = store.set(source, UiValue::I64(2));
    let _ = store.set(source, UiValue::I64(3));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 4);
    assert_eq!(store.get(sum), Some(&UiValue::I64(6)));
    assert_eq!(store.revision(sum), Some(2));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn rejected_graph_changes_preserve_pending_work_and_equality_cutoff() {
    use CompiledExpr::Direct;

    let mut store = DataStore::new();
    let [source, positive, sink, spare] =
        ["source", "positive", "sink", "spare"].map(|p| store.path(p));
    let filter = CompiledExpr::compile_expr("source > 0", |path| store.path(path)).unwrap();
    let _ = store.set(source, UiValue::I64(1));
    store
        .replace_computed([(positive, Some(filter.clone()))])
        .unwrap();
    store
        .replace_computed([(sink, Some(Direct(positive)))])
        .unwrap();
    let mut tree = UiTree::new();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 2);

    let _ = store.set(source, UiValue::I64(2));
    assert_eq!(
        store.replace_computed([(spare, Some(Direct(source))), (source, Some(Direct(sink)))]),
        Err(StoreError::Cycle)
    );
    let invalid = PathId(u32::MAX);
    assert_eq!(
        store.replace_computed([(sink, Some(Direct(invalid)))]),
        Err(StoreError::InvalidPath(invalid))
    );
    assert_eq!(
        store.replace_computed([(invalid, Some(Direct(source)))]),
        Err(StoreError::InvalidPath(invalid))
    );
    assert_eq!(store.get(spare), Some(&UiValue::Null));
    store
        .replace_computed([(positive, Some(filter.clone()))])
        .unwrap();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(store.get(sink), Some(&UiValue::Bool(true)));
    assert_eq!(store.revision(sink), Some(1));
    store.replace_computed([(positive, Some(filter))]).unwrap();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 0);

    store
        .replace_computed([(source, Some(Direct(sink))), (positive, None)])
        .unwrap();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 2);
    assert_eq!(store.get(source), Some(&UiValue::Null));
}

#[test]
fn computed_list_and_map_cut_off_on_shared_identity() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let toggle = store.path("toggle");
    let source = store.path("source");
    assert!(store.set(toggle, false.into()));
    assert!(store.set(source, 7.into()));
    let cases = [
        (
            "list",
            "toggle ? [source] : [source + 0]",
            UiValue::from(vec![7.into()]),
        ),
        (
            "map",
            "toggle ? {label: source} : {label: source + 0}",
            UiValue::from(std::collections::BTreeMap::from([(
                "label".into(),
                7.into(),
            )])),
        ),
    ];
    let paths = cases.map(|(name, expression, value)| {
        let shared = store.path(&format!("{name}_shared"));
        let fresh = store.path(name);
        let reused = store.path(&format!("{name}_reused"));
        assert!(store.set(shared, value.clone()));
        let fresh_expr = CompiledExpr::compile_expr(expression, |name| store.path(name)).unwrap();
        let reused_expr = CompiledExpr::compile_expr(
            &format!("toggle ? {name}_shared : {name}_shared"),
            |name| store.path(name),
        )
        .unwrap();
        store
            .replace_computed([(fresh, Some(fresh_expr)), (reused, Some(reused_expr))])
            .unwrap();
        (fresh, reused, value)
    });
    assert_eq!(store.flush(&mut tree).derived_evaluated, 4);
    for (fresh, reused, value) in &paths {
        assert_eq!(store.get(*fresh), Some(value));
        assert_eq!(store.get(*reused), Some(value));
        assert_eq!(store.revision(*fresh), Some(1));
        assert_eq!(store.revision(*reused), Some(1));
    }
    assert!(store.set(toggle, true.into()));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 4);
    for (fresh, reused, value) in &paths {
        assert_eq!(store.get(*fresh), Some(value));
        assert_eq!(store.get(*reused), Some(value));
        assert_eq!(store.revision(*fresh), Some(2));
        assert_eq!(store.revision(*reused), Some(1));
    }
}

#[test]
fn removing_bindings_repairs_pending_work_and_reverse_indices() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("label");
    let nodes = [(); 3].map(|_| tree.spawn(NodeKind::Text("".into()), NodeStyle::default()));
    let [first, kept, last] = nodes;
    let selected = Arc::new(CompiledExpr::compile_expr(r#"label == "three""#, |_| path).unwrap());
    let binding = || {
        vec![
            ("value".into(), Arc::new(CompiledExpr::Direct(path)), None),
            ("focusable".into(), selected.clone(), None),
        ]
    };
    for node in nodes {
        store.replace_bindings(&tree, node, binding());
    }
    assert!(store.set(path, UiValue::Str("one".into())));
    assert!(!store.set(path, UiValue::Str("one".into())));
    assert_eq!(store.flush(&mut tree).bindings_patched, 3);
    tree.clear_dirty();
    store.replace_bindings(&tree, kept, binding());
    assert_eq!(store.flush(&mut tree), FlushStats::default());

    let _ = store.set(path, UiValue::Str("two".into()));
    store.replace_bindings(&tree, kept, binding());
    store.replace_bindings::<BindingExpr>(&tree, first, []);
    assert!(store.set(path, UiValue::Str("three".into())));
    store.unsubscribe_node(tree.id(), first);
    store.unsubscribe_node(tree.id(), last);
    let stats = store.flush(&mut tree);
    assert_eq!(stats.bindings_evaluated, 2);
    assert_eq!(stats.bindings_patched, 2);
    assert_eq!(tree.dirty_nodes(), &[kept]);
    assert_eq!(
        tree.dirty_flags(kept),
        DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y
    );
    assert_eq!(tree.kind(kept), Some(&NodeKind::Text("three".into())));
    assert!(store.set(path, UiValue::Null));
    store.unsubscribe_node(tree.id(), kept);
    assert_eq!(store.flush(&mut tree), FlushStats::default());
    assert!(store.set(path, UiValue::Str("three".into())));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn reused_node_slots_drop_the_old_subscription_before_adding_a_new_one() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let old_path = store.path("old");
    let next_path = store.path("next");
    let binding = |path| [("value".into(), Arc::new(CompiledExpr::Direct(path)), None)];
    let old = tree.spawn(NodeKind::Text("old".into()), NodeStyle::default());
    store.replace_bindings(&tree, old, binding(old_path));
    let _ = tree.remove_subtree(old);
    let next = tree.spawn(NodeKind::Text("next".into()), NodeStyle::default());
    store.replace_bindings(&tree, next, binding(next_path));

    let _ = store.set(old_path, UiValue::Str("stale value".into()));
    let _ = store.set(next_path, UiValue::Str("new value".into()));
    let stats = store.flush(&mut tree);
    assert_eq!(stats.bindings_evaluated, 1);
    assert_eq!(tree.kind(next), Some(&NodeKind::Text("new value".into())));
}

#[test]
fn lagged_removals_prune_retired_bindings_and_keep_live_ones() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let gone = store.key::<i64>("gone");
    let kept = store.key::<i64>("kept");
    let [retired, live] = [gone, kept].map(|key| {
        let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let expr = Arc::new(CompiledExpr::Direct(key.id()));
        store.replace_bindings(&tree, node, [("value".into(), expr, None)]);
        node
    });
    store.flush(&mut tree);
    let mut cursor = tree.removal_cursor();
    assert!(tree.remove_subtree(retired));
    for _ in 0..8192 {
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(tree.remove_subtree(node));
    }
    assert!(tree.drain_removals(&mut cursor).is_err());

    assert!(store.set_typed(gone, 1));
    assert!(store.set_typed(kept, 2));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(tree.kind(live), Some(&NodeKind::Text("2".into())));
    assert!(tree.remove_subtree(live));
    assert!(store.set_typed(kept, 3));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn pre_applied_bindings_cancel_pending_work_for_their_property() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("label");
    let _ = store.set(path, UiValue::Str("initial".into()));
    let expr = Arc::new(CompiledExpr::Direct(path));
    let binding = |seed| vec![("value".into(), Arc::clone(&expr), seed)];
    let [seeded, waiting] = [(); 2].map(|_| {
        let node = tree.spawn(NodeKind::Text("initial".into()), NodeStyle::default());
        store.replace_bindings(&tree, node, binding(Some(UiValue::Str("initial".into()))));
        node
    });
    assert_eq!(store.flush(&mut tree), FlushStats::default());

    let value = UiValue::Str("updated".into());
    let _ = store.set(path, value.clone());
    assert!(
        tree.node_mut(seeded)
            .is_ok_and(|mut node| node.apply_property("value", &value))
    );
    store.replace_bindings(&tree, seeded, binding(Some(value)));
    store.replace_bindings(&tree, waiting, binding(None));
    assert_eq!(
        store.flush(&mut tree),
        FlushStats {
            bindings_evaluated: 1,
            bindings_patched: 1,
            ..FlushStats::default()
        }
    );
    assert_eq!(tree.kind(waiting), Some(&NodeKind::Text("updated".into())));
}

#[test]
fn pre_applied_selectors_compare_against_the_seeded_selection() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = store.path("selected");
    let expr = Arc::new(CompiledExpr::compile_expr("selected == 2", |_| path).unwrap());
    let binding = |seed| vec![("focusable".into(), Arc::clone(&expr), seed)];
    let _ = store.set(path, UiValue::I64(1));
    store.replace_bindings(&tree, node, binding(None));
    store.flush(&mut tree);

    let _ = store.set(path, UiValue::I64(2));
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("focusable", &UiValue::Bool(true)))
    );
    store.replace_bindings(&tree, node, binding(Some(UiValue::Bool(true))));
    assert_eq!(store.flush(&mut tree), FlushStats::default());

    let _ = store.set(path, UiValue::I64(1));
    assert!(
        tree.node_mut(node)
            .is_ok_and(|mut node| node.apply_property("focusable", &UiValue::Bool(false)))
    );
    store.replace_bindings(&tree, node, binding(Some(UiValue::Bool(false))));
    let _ = store.set(path, UiValue::I64(2));
    assert_eq!(
        store.flush(&mut tree),
        FlushStats {
            bindings_evaluated: 1,
            bindings_patched: 1,
            ..FlushStats::default()
        }
    );
    assert_eq!(
        tree.style(node).unwrap().focus_mode,
        fret_core::FocusMode::All
    );
}

#[test]
fn replacing_an_unsorted_binding_list_keeps_pending_work_and_uses_the_last_duplicate() {
    use BindingExpr::Direct;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
    let [label, discarded, focus] = ["label", "discarded", "focus"].map(|name| store.path(name));
    let _ = store.set(label, "initial".into());
    let _ = store.set(discarded, "wrong".into());
    let _ = store.set(focus, true.into());
    store.replace_bindings(
        &tree,
        node,
        [
            ("value".into(), Direct(label), None),
            ("focusable".into(), Direct(focus), None),
        ],
    );
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 2);

    assert!(store.set(label, "updated".into()));
    store.replace_bindings(
        &tree,
        node,
        [
            ("value".into(), Direct(discarded), None),
            ("focusable".into(), Direct(focus), None),
            ("value".into(), Direct(label), None),
        ],
    );
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("updated".into())));
    assert_eq!(
        tree.style(node).unwrap().focus_mode,
        fret_core::FocusMode::All
    );

    assert!(store.set(discarded, "still unrelated".into()));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn selector_work_is_bucketed_per_tree_and_removable_with_pending_work() {
    let mut store = DataStore::new();
    let selected = store.key::<i64>("selected");
    let _ = store.set_typed(selected, 1);
    let mut mount = || {
        let mut tree = UiTree::new();
        let nodes: Vec<_> = (0..128)
            .map(|index| {
                let node = tree.spawn(NodeKind::Box, NodeStyle::default());
                let expr =
                    CompiledExpr::compile_expr(&format!("selected == {index}"), |_| selected.id())
                        .unwrap();
                store.replace_bindings(&tree, node, [("focusable".into(), expr, None)]);
                node
            })
            .collect();
        assert_eq!(store.flush(&mut tree).bindings_evaluated, nodes.len());
        (tree, nodes)
    };
    let (mut hud, hud_nodes) = mount();
    let (mut world, world_nodes) = mount();
    assert_eq!(hud_nodes, world_nodes);
    assert_ne!(hud.id(), world.id());
    let selection = |tree: &UiTree| {
        hud_nodes
            .iter()
            .position(|&id| tree.style(id).unwrap().focus_mode == fret_core::FocusMode::All)
    };

    let _ = store.set_typed(selected, 2);
    assert_eq!(store.flush(&mut hud).bindings_evaluated, 2);
    assert_eq!((selection(&hud), selection(&world)), (Some(2), Some(1)));
    let _ = store.set_typed(selected, 3);
    assert_eq!(store.flush(&mut world).bindings_evaluated, 2);
    assert_eq!(store.flush(&mut hud).bindings_evaluated, 2);
    assert_eq!((selection(&hud), selection(&world)), (Some(3), Some(3)));
    let _ = store.set_typed(selected, 4);
    store.remove_tree(world.id());
    assert_eq!(store.flush(&mut world), FlushStats::default());
    assert_eq!(store.flush(&mut hud).bindings_evaluated, 2);
    assert_eq!((selection(&hud), selection(&world)), (Some(4), Some(3)));
}

#[test]
fn value_bindings_resume_with_the_latest_source_after_an_edit() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Text("original".into()), NodeStyle::default());
    let path = store.path("label");
    let original = UiValue::Str("original".into());
    let _ = store.set(path, original.clone());
    store.replace_bindings(
        &tree,
        node,
        vec![(
            "value".into(),
            Arc::new(CompiledExpr::Direct(path)),
            Some(original),
        )],
    );

    tree.set_text_editing(node, true);
    let _ = store.set(path, UiValue::Str("latest".into()));
    let stats = store.flush(&mut tree);
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (1, 0));
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("original".into())));

    tree.set_text_editing(node, false);
    tree.clear_dirty();
    assert_eq!(store.flush(&mut tree).bindings_patched, 1);
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("latest".into())));
}

#[test]
fn action_drain_applies_qualified_local_state_and_preserves_host_events() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let qualified = MountId("mod.hud".into()).qualify("tab");
    let local = store.path_with_origin(&qualified, PathOrigin::Local);
    store.set_default(local, UiValue::I64(1));
    let host = store.key::<i32>("tab");
    let _ = store.set_typed(host, 3);
    let token = store.path("$env.reduced-motion");
    assert_eq!(store.find_path(&qualified), Some(local));
    assert_eq!(store.origin(token), Some(PathOrigin::Token));
    let edit = |path, value, phase| UiAction::SetPath {
        source: node,
        surface: tree.surface_origin(node),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path,
        mode: EditMode::Absolute(value),
        phase,
        reason: fret_core::ChangeReason::Typing,
        source_kind: ChangeSource::Keyboard,
    };
    let host_edit = edit(host.id(), UiValue::I64(42), EditPhase::Live);
    let host_cancel = edit(host.id(), UiValue::Null, EditPhase::Cancel);
    let trigger = UiAction::Trigger {
        source: node,
        action: ActionId(0),
        payload: None,
        source_kind: ChangeSource::Keyboard,
        seat: fret_core::SeatId::PRIMARY,
        surface: tree.surface_origin(node),
        tx: fret_core::TransactionId(17),
        point: None,
        command_context: None,
    };
    for action in [
        edit(local, UiValue::Null, EditPhase::Cancel),
        host_cancel.clone(),
        edit(local, UiValue::Null, EditPhase::Live),
        edit(local, UiValue::I64(8), EditPhase::Commit),
        edit(local, UiValue::I64(9), EditPhase::Cancel),
        host_edit.clone(),
        edit(token, UiValue::Bool(true), EditPhase::Live),
        trigger.clone(),
    ] {
        tree.emit_action(action);
    }
    assert_eq!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>(),
        [host_cancel, host_edit, trigger]
    );
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    store.set_default(local, UiValue::I64(9));
    assert_eq!(store.get(local), Some(&UiValue::I64(8)));
    assert_eq!(store.revision(local), Some(3));
    assert_eq!(store.get_typed(host), Some(3));
    assert_eq!(store.get(token), Some(&UiValue::Null));
}

#[test]
fn relative_local_edits_use_one_baseline_and_respect_an_external_write() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = store.path_with_origin("offset", PathOrigin::Local);
    let start = (1_i64 << 53) + 1;
    assert!(store.set(path, start.into()));
    tree.set_write_bindings(
        node,
        &[(
            "value".into(),
            WriteBinding {
                path,
                commit: CommitPolicy::Session,
            },
        )],
    );
    let edit = |tree: &mut UiTree, store: &mut DataStore, phase, delta, expected: i64| {
        assert!(tree.edit_bound_value(
            node,
            "value",
            ValueEdit {
                mode: EditMode::RelativeDelta(delta),
                phase,
                trigger: CommitPolicy::Session,
                source_kind: ChangeSource::Mouse,
            }
        ));
        assert!(store.publish_frame(tree, []).unwrap().actions.is_empty());
        assert_eq!(store.get(path), Some(&UiValue::I64(expected)));
    };
    edit(&mut tree, &mut store, EditPhase::Begin, 0.0, start);
    edit(&mut tree, &mut store, EditPhase::Live, 1.0, start + 1);
    edit(&mut tree, &mut store, EditPhase::Live, 2.0, start + 2);
    edit(&mut tree, &mut store, EditPhase::Cancel, 0.0, start);
    edit(&mut tree, &mut store, EditPhase::Begin, 0.0, start);
    edit(&mut tree, &mut store, EditPhase::Live, 4.0, start + 4);
    edit(&mut tree, &mut store, EditPhase::Commit, 4.0, start + 4);

    edit(&mut tree, &mut store, EditPhase::Begin, 0.0, start + 4);
    edit(&mut tree, &mut store, EditPhase::Live, -1.0, start + 3);
    assert!(store.set(path, 42_i64.into()));
    edit(&mut tree, &mut store, EditPhase::Cancel, 0.0, 42);
}

#[test]
fn retiring_a_local_channel_cancels_only_its_saved_edit() {
    let source = r#"
        @fret(1)

        state position: Vec3 = initial
        template Main {
            if (visible) {
                text_input &editor {
                    key: "editor";
                    value <=> position.y
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let initial = store.path("initial");
    let visible = store.path("visible");
    assert!(store.set(initial, UiValue::Vec3([1.0, 2.0, 3.0])));
    assert!(store.set(visible, true.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let editor = tree.find_by_key(mount.root(), "editor").unwrap();
    let position = store
        .find_path(&mount.namespace().qualify("position"))
        .unwrap();
    let path = mount.write_binding(editor, "value").unwrap().path;
    let root = mount.root();
    tree.with_input_origin(root, SeatId(3), |tree| {
        tree.emit_path_edit(
            editor,
            path,
            EditMode::Absolute(2.0.into()),
            EditPhase::Begin,
            ChangeSource::Gamepad,
        );
    });
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.with_input_origin(other, SeatId(5), |tree| {
        tree.emit_path_edit(
            editor,
            path,
            EditMode::Absolute(100.0.into()),
            EditPhase::Commit,
            ChangeSource::Gamepad,
        );
    });
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(position), Some(&UiValue::Vec3([1.0, 2.0, 3.0])));
    tree.with_input_origin(root, SeatId(3), |tree| {
        tree.emit_path_edit(
            editor,
            path,
            EditMode::Absolute(7.0.into()),
            EditPhase::Live,
            ChangeSource::Gamepad,
        );
    });
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(position), Some(&UiValue::Vec3([1.0, 7.0, 3.0])));

    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: editor,
        pointer_lock: false,
        cancel_on_escape: true,
    }));
    assert!(store.set(position, UiValue::Vec3([42.0, 7.0, 3.0])));
    assert!(store.set(visible, false.into()));
    tree.with_input_origin(other, SeatId(5), |tree| mount.flush(tree, &mut store))
        .unwrap();
    assert!(tree.kind(editor).is_none());
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::SetPath {
            phase: EditPhase::Cancel,
            seat: SeatId(3),
            ..
        }]
    ));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(position), Some(&UiValue::Vec3([42.0, 2.0, 3.0])));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.revision(path), None);
}

#[test]
fn session_cancels_to_the_store_snapshot_without_overwriting_an_external_edit() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = store.path_with_origin("name", PathOrigin::Local);
    assert!(store.set(path, "canonical".into()));
    tree.set_write_bindings(
        node,
        &[(
            "value".into(),
            WriteBinding {
                path,
                commit: CommitPolicy::Session,
            },
        )],
    );
    let edit = |tree: &mut UiTree, store: &mut DataStore, phase, text: &str, expected| {
        assert!(tree.edit_bound_value(
            node,
            "value",
            ValueEdit {
                mode: EditMode::Absolute(text.into()),
                phase,
                trigger: CommitPolicy::Session,
                source_kind: ChangeSource::Keyboard,
            },
        ));
        assert!(store.publish_frame(tree, []).unwrap().actions.is_empty());
        assert_eq!(store.get(path).and_then(UiValue::as_str), Some(expected));
    };
    edit(
        &mut tree,
        &mut store,
        EditPhase::Begin,
        "stale",
        "canonical",
    );
    edit(&mut tree, &mut store, EditPhase::Live, "draft", "draft");
    edit(&mut tree, &mut store, EditPhase::Begin, "draft", "draft");
    edit(
        &mut tree,
        &mut store,
        EditPhase::Cancel,
        "stale",
        "canonical",
    );
    edit(
        &mut tree,
        &mut store,
        EditPhase::Begin,
        "canonical",
        "canonical",
    );
    edit(&mut tree, &mut store, EditPhase::Commit, "commit", "commit");
    edit(&mut tree, &mut store, EditPhase::Cancel, "stale", "commit");
    edit(&mut tree, &mut store, EditPhase::Begin, "commit", "commit");
    edit(&mut tree, &mut store, EditPhase::Live, "draft", "draft");
    assert!(store.set(path, "external".into()));
    edit(&mut tree, &mut store, EditPhase::Live, "late", "external");
    edit(
        &mut tree,
        &mut store,
        EditPhase::Cancel,
        "commit",
        "external",
    );
}

#[test]
fn keyed_projection_writes_only_its_matched_row_after_reorder() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let list = store.path_with_origin("rows", PathOrigin::Local);
    let row = |id: i64, name: &str| {
        UiValue::Object(Arc::new(
            [
                (
                    "meta".into(),
                    UiValue::Object(Arc::new([("id".into(), id.into())].into_iter().collect())),
                ),
                ("name".into(), name.into()),
            ]
            .into_iter()
            .collect(),
        ))
    };
    let [first, second] = [row(1, "first"), row(2, "second")];
    assert!(store.set(list, UiValue::List([first.clone(), second.clone()].into())));
    let key = ValueKey::I64(1);
    let projected = store.project_row(list, "meta.id", &key, 0, "name").unwrap();
    let stable_key = store.project_row(list, "meta.id", &key, 0, "meta").unwrap();
    let sibling = store
        .project_row(list, "meta.id", &ValueKey::I64(2), 1, "name")
        .unwrap();
    let inspected = store.inspect_path(projected).unwrap();
    assert_eq!(inspected.dependencies, [list]);
    assert!(inspected.writable);
    assert!(
        store
            .inspect_path(list)
            .unwrap()
            .dependents
            .contains(&projected)
    );
    assert_eq!(
        store.edit_inspected_path(projected, "first".into()),
        Ok(false)
    );
    assert_eq!(
        store.edit_inspected_path(stable_key, UiValue::Null),
        Err(InspectionWriteError::ReadOnly)
    );
    let [name, other] = ["first", "second"]
        .map(|text| tree.spawn(NodeKind::Text(text.into()), NodeStyle::default()));
    store.replace_bindings(&tree, name, [("value".into(), projected, None)]);
    store.replace_bindings(&tree, other, [("value".into(), sibling, None)]);
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 2);
    assert!(store.set(list, UiValue::List([second.clone(), first].into())));
    assert_eq!(
        store.project_row(list, "meta.id", &key, 1, "name"),
        Some(projected)
    );
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
    assert!(!store.set(stable_key, UiValue::Null));
    let revision = store.revision(sibling);
    let action = UiAction::SetPath {
        source: name,
        surface: tree.surface_origin(name),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path: projected,
        mode: EditMode::Absolute("edited".into()),
        reason: fret_core::ChangeReason::Typing,
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Keyboard,
    };
    tree.emit_action(action);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let Some(UiValue::List(rows)) = store.get(list) else {
        panic!("expected list")
    };
    let (UiValue::Object(actual), UiValue::Object(original)) = (&rows[0], second) else {
        panic!("expected objects")
    };
    assert!(Arc::ptr_eq(actual, &original));
    assert_eq!(rows[1], row(1, "edited"));
    assert_eq!(store.revision(sibling), revision);
    assert_eq!(tree.kind(name), Some(&NodeKind::Text("edited".into())));
    assert_eq!(tree.kind(other), Some(&NodeKind::Text("second".into())));
    assert!(store.set(list, UiValue::List([row(2, "second")].into())));
    assert!(!store.set(projected, "not a replacement row".into()));
    assert!(store.set_privacy(list, PathPrivacy::Secret));
    assert_eq!(
        store.inspect_path(sibling).unwrap().value,
        InspectedValue::Redacted
    );
}

#[test]
fn direct_row_writes_validate_the_root_list_schema_without_dirtying_siblings() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let list = store.path("inventory");
    let row = |id: i64, count: i64| {
        UiValue::from(std::collections::BTreeMap::from([
            ("id".into(), id.into()),
            ("count".into(), count.into()),
        ]))
    };
    let original = UiValue::from(vec![row(1, 7), row(2, 9)]);
    assert!(store.set(list, original.clone()));
    let blueprint = parse_blueprint(
        r#"@fret(1)
struct Row { id: Int; count: Int }
extern rows: List<Row> = "inventory"
state local_rows: List<Row>? = rows
template Main { text { value: len(local_rows) } }
"#,
    )
    .unwrap();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let local = store
        .find_path(&mount.namespace().qualify("local_rows"))
        .unwrap();
    for list in [list, local] {
        let [first, second] = [0, 1].map(|index| {
            store
                .project_row(list, "id", &ValueKey::I64(index as i64 + 1), index, "count")
                .unwrap()
        });
        for path in [first, second] {
            let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
            store.replace_bindings(&tree, node, [("value".into(), path, None)]);
        }
        store.flush(&mut tree);
        let revisions = [list, first, second].map(|path| store.revision(path));
        assert!(!store.set(first, "invalid".into()));
        assert_eq!(store.get(list), Some(&original));
        assert_eq!(store.get(first), Some(&7.into()));
        assert_eq!(
            [list, first, second].map(|path| store.revision(path)),
            revisions
        );
        assert_eq!(store.flush(&mut tree), FlushStats::default());

        assert!(store.set(first, 8.into()));
        assert_eq!(
            store.get(list),
            Some(&UiValue::from(vec![row(1, 8), row(2, 9)]))
        );
        assert_eq!(store.get(first), Some(&8.into()));
        assert_eq!(store.revision(second), revisions[2]);
        assert_eq!(
            store.flush(&mut tree).bindings_evaluated,
            1 + usize::from(list == local)
        );
    }
}

#[test]
fn dirty_bindings_wait_behind_hidden_ancestors_and_closed_layers() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("name");
    assert!(store.set(path, "first".into()));
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let parking = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.display = Display::None),
    );
    let panel = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel_text = tree.spawn(NodeKind::Text("stale".into()), NodeStyle::default());
    let overlay = tree.spawn(NodeKind::Box, NodeStyle::default());
    let overlay_text = tree.spawn(NodeKind::Text("stale".into()), NodeStyle::default());
    for (parent, child) in [
        (root, parking),
        (parking, panel),
        (panel, panel_text),
        (overlay, overlay_text),
    ] {
        tree.append_child(parent, child).unwrap();
    }
    let layer = Layer::new(overlay, LayerKind::Popover);
    tree.open_layer(root, layer).unwrap();
    assert!(tree.close_layer(overlay));
    for node in [panel_text, overlay_text] {
        store.replace_bindings(&tree, node, [("value".into(), path, None)]);
    }
    assert_eq!(store.flush(&mut tree), FlushStats::default());
    for latest in ["middle", "latest"] {
        assert!(store.set(path, latest.into()));
        assert_eq!(store.flush(&mut tree), FlushStats::default());
    }
    for node in [panel_text, overlay_text] {
        assert_eq!(tree.kind(node), Some(&NodeKind::Text("stale".into())));
    }
    tree.append_child(root, panel).unwrap();
    tree.open_layer(root, layer).unwrap();
    tree.clear_dirty();
    let stats = store.flush(&mut tree);
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (2, 2));
    for node in [panel_text, overlay_text] {
        assert_eq!(tree.kind(node), Some(&NodeKind::Text("latest".into())));
    }
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn unmounted_tree_flush_does_not_publish_input_into_host_paths() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    store.flush(&mut tree);
    assert!(store.find_path("ui.input.device").is_none());
    assert!(store.find_path("$input.device").is_none());
}

#[test]
fn retiring_mounts_reclaims_names_without_aliasing_existing_readers() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut peer = UiTree::new();
    let host = store.key::<i64>("host_value");
    let mirror = store.key::<i64>("mirror");
    let _ = store.set_typed(host, 8);
    let document = || {
        parse_blueprint(
            r#"
@fret(1)

state count: Int = 4
computed total: Value = count + host_value
@tokens {
    base: 2
}
template Main {
    text {
        value: f"{total} {$(base)} {$(missing)}"
    }
}
"#,
        )
        .unwrap()
    };
    let namespace = MountId("test.session".into());
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        document(),
        "Main",
        Some(namespace.clone()),
    )
    .unwrap();
    let count_name = namespace.qualify("count");
    let count = store.find_path(&count_name).unwrap();
    let watched = ["count", "total", "$base", "$missing"]
        .map(|name| store.find_path(&namespace.qualify(name)).unwrap());
    let label = peer.spawn(NodeKind::Text("".into()), NodeStyle::default());
    let stale_expression = CompiledExpr::compile_expr("count + 1", |_| count).unwrap();
    store.replace_bindings(&peer, label, [("value".into(), stale_expression, None)]);
    store
        .replace_computed([(mirror.id(), Some(CompiledExpr::Direct(count)))])
        .unwrap();
    store.flush(&mut peer);
    assert_eq!(peer.kind(label), Some(&NodeKind::Text("5".into())));
    assert_eq!(store.get_typed(mirror), Some(4));

    mount.unmount(&mut tree, &mut store);
    let fresh =
        mount_blueprint(&mut tree, &mut store, document(), "Main", Some(namespace)).unwrap();
    let replacement = store.find_path(&count_name).unwrap();
    for id in watched {
        assert_eq!(store.resolve_path(id), None);
        assert_eq!(store.get(id), None);
        assert_eq!(store.revision(id), None);
        assert!(!store.set(id, 99_i64.into()));
    }
    assert_ne!(count, replacement);
    assert_eq!(store.get(replacement), Some(&UiValue::I64(4)));
    assert!(store.set(replacement, 17_i64.into()));
    store.flush(&mut peer);
    assert_eq!(peer.kind(label), Some(&NodeKind::Text("5".into())));
    assert_eq!(store.get_typed(mirror), None);

    let fresh_id = fresh.tree_id();
    store.remove_tree(fresh_id);
    assert_eq!(store.find_path(&count_name), None);
    assert_eq!(store.get_typed(host), Some(8));
    store
        .replace_computed([(mirror.id(), Some(CompiledExpr::Direct(host.id())))])
        .unwrap();
    store.flush(&mut peer);
    assert_eq!(store.get_typed(mirror), Some(8));
}

#[test]
fn dropped_anonymous_mounts_do_not_hide_later_paths_from_inspection() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let document = || {
        parse_blueprint(
            r#"@fret(1)
state local: Int = 4; template Main { box }"#,
        )
        .unwrap()
    };
    for _ in 0..80 {
        let mount = mount_blueprint(&mut tree, &mut store, document(), "Main", None).unwrap();
        let name = mount.namespace().qualify("local");
        let id = store.find_path(&name).unwrap();
        drop(mount);
        store.flush(&mut tree);
        assert_eq!(store.find_path(&name), None);
        assert_eq!(store.resolve_path(id), None);
    }
    let baseline = store.inspect_paths(usize::MAX).count();
    for index in 0..80 {
        store.path(&format!("host.{index}"));
    }
    let last = store.path("host.final");
    let _ = store.set(last, 42_i64.into());
    assert_eq!(store.inspect_paths(6).count(), 6);
    assert_eq!(store.inspect_paths(usize::MAX).count(), baseline + 81);
    assert_eq!(
        store.inspect_paths(usize::MAX).last(),
        Some((last, "host.final", Some(&UiValue::I64(42))))
    );
}

#[test]
fn rejected_mount_transaction_restores_live_names_and_recycles_only_its_paths() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let baseline = parse_blueprint(
        r#"@fret(1)
state count: Int = 4; template Main { text { value: count } }"#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, baseline, "Main", None).unwrap();
    let new_name = mount.namespace().qualify("extra");
    let old_name = mount.namespace().qualify("count");
    let count = store.find_path(&old_name).unwrap();
    let before = store.inspect_paths(usize::MAX).count();

    let invalid = parse_blueprint(
        r#"
@fret(1)

state count: Int = 5
state extra: Int = 9
computed loop: Value = loop + 1
template Main {
    text {
        value: extra
    }
}
"#,
    )
    .unwrap();
    assert!(patch_blueprint(&mut tree, &mut store, &mut mount, invalid).is_err());
    assert_eq!(store.inspect_paths(usize::MAX).count(), before);
    assert_eq!(store.find_path(&new_name), None);
    assert_eq!(store.find_path(&old_name), Some(count));
    assert_eq!(store.get(count), Some(&UiValue::I64(4)));
}

#[test]
fn non_finite_writes_are_rejected_at_every_numeric_leaf() {
    let mut store = DataStore::new();
    let path = store.path("value");
    let invalid = [
        UiValue::F64(f64::NAN),
        UiValue::F64(f64::INFINITY),
        UiValue::Vec2([0.0, f32::NEG_INFINITY]),
        UiValue::Vec3([f32::NAN, 0.0, 1.0]),
        UiValue::Vec4([0.0, 1.0, 2.0, f32::NAN]),
        UiValue::Color(Color::from_linear(0.1, f32::NAN, 0.2, 1.0)),
        UiValue::Length(Length::SafeInset(SafeEdge::Top, f32::INFINITY)),
    ];
    for value in invalid {
        assert!(!store.set(path, value.clone()));
        let object = std::collections::BTreeMap::from([("leaf".into(), value)]);
        assert!(!store.set(path, UiValue::from(vec![UiValue::from(object)])));
    }
    assert_eq!(store.revision(path), Some(0));
    store.set_default(path, 2_f64.into());
    assert_eq!(store.get(path), Some(&UiValue::F64(2.0)));
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let revision = store.revision(path);
    let action = UiAction::SetPath {
        source: root,
        surface: tree.surface_origin(root),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path,
        mode: EditMode::Absolute(f64::NAN.into()),
        reason: fret_core::ChangeReason::Programmatic,
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Keyboard,
    };
    assert!(tree.try_emit_action(action));
    let batch = store.publish_frame(&mut tree, []).unwrap();
    assert!(batch.actions.is_empty());
    assert_eq!(batch.settlements.len(), 1);
    assert_eq!(
        batch.settlements[0].outcome,
        fret_data::frame::SettlementOutcome::Rejected
    );
    assert_eq!(store.revision(path), revision);
    assert_eq!(store.get(path), Some(&UiValue::F64(2.0)));
}

#[test]
fn nested_value_changes_preserve_float_bits_and_reject_non_finite_computed_results() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let source = store.path("source");
    let output = store.path("output");
    let nested = |value| {
        UiValue::from(std::collections::BTreeMap::from([(
            "list".into(),
            UiValue::from(vec![UiValue::Vec2([value, 7.0])]),
        )]))
    };
    assert!(store.set(source, nested(0.0)));
    store
        .replace_computed([(output, Some(CompiledExpr::Direct(source)))])
        .unwrap();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);

    assert!(store.set(source, nested(-0.0)));
    assert!(!store.set(source, nested(-0.0)));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(store.revision(output), Some(2));
    let list = store.get(output).unwrap().as_object().unwrap()["list"]
        .as_list()
        .unwrap();
    assert_eq!(list[0].as_vec2().unwrap()[0].to_bits(), (-0_f32).to_bits());

    store
        .replace_computed([(output, Some(CompiledExpr::literal(nested(f32::NAN))))])
        .unwrap();
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(store.get(output), Some(&UiValue::Null));
    assert_eq!(store.revision(output), Some(3));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
}

#[test]
fn secret_writes_advance_revisions_without_exposing_or_refreshing_the_value() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let path = store.key::<i64>("secret");
    let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
    store.replace_bindings(&tree, node, [("value".into(), path.id(), None)]);
    assert!(store.set_typed(path, 41));
    store.flush(&mut tree);
    assert!(store.set_privacy(path.id(), PathPrivacy::Secret));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    let revision = store.revision(path.id()).unwrap();

    assert!(store.set_typed(path, 42));
    assert!(!store.set_typed(path, 42));
    assert_eq!(store.revision(path.id()), Some(revision + 1));
    assert_eq!(store.get_typed(path), Some(42));
    assert_eq!(store.flush(&mut tree), FlushStats::default());
    assert_eq!(tree.kind(node), Some(&NodeKind::Text("".into())));
    assert_eq!(
        store
            .inspect_paths(usize::MAX)
            .find(|(id, _, _)| *id == path.id()),
        Some((path.id(), "secret", None))
    );
}

#[test]
fn inspection_distinguishes_null_and_lists_subscribers_across_trees() {
    let mut store = DataStore::new();
    let [empty, source, derived] = ["empty", "source", "derived"].map(|name| store.path(name));
    assert_eq!(
        store.inspect_path(empty).unwrap().value,
        InspectedValue::Uninitialized
    );
    assert_eq!(store.edit_inspected_path(empty, UiValue::Null), Ok(false));
    assert_eq!(
        store.inspect_path(empty).unwrap().value,
        InspectedValue::Public(&UiValue::Null)
    );
    store
        .replace_computed([(derived, Some(CompiledExpr::Direct(source)))])
        .unwrap();
    let mut trees = [UiTree::new(), UiTree::new()];
    assert_eq!(
        store.inspect_path(derived).unwrap().value,
        InspectedValue::Uninitialized
    );
    store.flush(&mut trees[0]);
    assert_eq!(store.edit_inspected_path(source, 12_i64.into()), Ok(true));
    assert_eq!(store.edit_inspected_path(source, 12_i64.into()), Ok(false));
    assert_eq!(
        store.inspect_path(derived).unwrap().value,
        InspectedValue::Public(&UiValue::Null)
    );
    let expected = trees.each_mut().map(|tree| {
        let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        store.replace_bindings(tree, node, [("value".into(), derived, None)]);
        store.flush(tree);
        BindingSubscriber {
            tree: tree.id(),
            node,
            property: "value",
        }
    });
    let source_info = store.inspect_path(source).unwrap();
    assert_eq!(source_info.dependents, [derived]);
    assert!(source_info.writable);
    let info = store.inspect_path(derived).unwrap();
    assert_eq!(info.name, Some("derived"));
    assert_eq!(info.kind, Some(ValueKind::I64));
    assert_eq!(info.value, InspectedValue::Public(&UiValue::I64(12)));
    assert_eq!(info.dependencies, [source]);
    assert!(!info.writable);
    assert_eq!(info.subscribers.len(), 2);
    assert!(
        expected
            .iter()
            .all(|reader| info.subscribers.contains(reader))
    );
    assert_eq!(
        store.edit_inspected_path(derived, 13_i64.into()),
        Err(InspectionWriteError::ReadOnly)
    );
}

#[test]
fn inspection_omits_subscriptions_from_mounts_pending_removal() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut other_tree = UiTree::new();
    let path = store.path("shared");
    assert!(store.set(path, "value".into()));
    let blueprint = parse_blueprint(
        "@fret(1)\nextern shared: String\ntemplate Main { text { value: shared } }",
    )
    .unwrap();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint.clone(), "Main", None).unwrap();
    let other_mount =
        mount_blueprint(&mut other_tree, &mut store, blueprint, "Main", None).unwrap();
    let [node, other] = [
        tree.children(mount.root())[0],
        other_tree.children(other_mount.root())[0],
    ];
    assert_eq!(store.inspect_path(path).unwrap().subscribers.len(), 2);
    drop(mount);
    assert!(tree.kind(node).is_some());
    let remaining = BindingSubscriber {
        tree: other_tree.id(),
        node: other,
        property: "value",
    };
    assert_eq!(store.inspect_path(path).unwrap().subscribers, [remaining]);
    store.flush(&mut tree);
    assert_eq!(store.inspect_path(path).unwrap().subscribers, [remaining]);

    assert!(other_tree.remove_subtree(other));
    assert!(
        store
            .inspect_path_with_tree(path, &other_tree)
            .unwrap()
            .subscribers
            .is_empty()
    );
}

#[test]
fn inspection_writes_use_live_extern_contracts() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let blueprint = parse_blueprint(
        r#"
        @fret(1)

        extern count: Int = "count"
        extern readonly locked: Bool = "locked"
        template Main {
            text {
                value: f"{count} {locked ? "true" : "false"}"
            }
        }
        "#,
    )
    .unwrap();
    let _mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let count = store.find_path("count").unwrap();
    let locked = store.find_path("locked").unwrap();
    let info = store.inspect_path(count).unwrap();
    assert_eq!(info.kind, Some(ValueKind::I64));
    assert!(info.writable);
    assert_eq!(
        store.edit_inspected_path(count, true.into()),
        Err(InspectionWriteError::TypeMismatch {
            expected: ValueKind::I64,
            actual: ValueKind::Bool,
        })
    );
    assert_eq!(
        store.edit_inspected_path(count, UiValue::F64(f64::NAN)),
        Err(InspectionWriteError::NonFinite)
    );
    assert_eq!(
        store.inspect_path(count).unwrap().value,
        InspectedValue::Uninitialized
    );
    assert_eq!(store.edit_inspected_path(count, 7_i64.into()), Ok(true));
    assert_eq!(
        store.edit_inspected_path(locked, true.into()),
        Err(InspectionWriteError::ReadOnly)
    );
}

#[test]
fn inspection_writes_publish_decoded_codec_values() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let width = store.path("width");
    assert!(store.set(width, "8px".into()));
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern width: Length @codec("length-text")
template Main {
    box { width: width }
    button { on click => emit write_intent(width, proposal) }
}
"#,
    )
    .unwrap();
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let [node, button]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(store.get(width), Some(&Length::Px(8.0).into()));
    assert_eq!(store.edit_inspected_path(width, "12px".into()), Ok(true));
    assert_eq!(store.get(width), Some(&Length::Px(12.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(node).unwrap().width, Length::Px(12.0));
    let revision = store.revision(width);
    assert_eq!(store.edit_inspected_path(width, "12px".into()), Ok(false));
    assert!(store.edit_inspected_path(width, "invalid".into()).is_err());
    assert_eq!(store.revision(width), revision);
    assert_eq!(store.get(width), Some(&Length::Px(12.0).into()));

    let proposal = store.find_path("proposal").unwrap();
    assert!(store.set(proposal, "17px".into()));
    assert!(tree.trigger(button, &fret_core::EventKind::Click, ChangeSource::Mouse));
    let actions = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [UiAction::SetPath {
        path, mode: EditMode::Absolute(UiValue::Length(Length::Px(17.0))), ..
    }] if *path == width));
    assert_eq!(store.get(width), Some(&Length::Px(12.0).into()));
    assert_eq!(store.revision(width), revision);
}

#[test]
fn inspection_revision_checks_cover_uninitialized_and_unchanged_values() {
    let mut store = DataStore::new();
    let path = store.path("counter");
    let uninitialized = store.revision(path).unwrap();
    assert!(store.set(path, 8.into()));
    let latest = store.revision(path).unwrap();
    assert_eq!(
        store.edit_inspected_path_if_revision(path, uninitialized, 8.into()),
        Err(InspectionWriteError::RevisionConflict)
    );
    assert_eq!(
        store.edit_inspected_path_if_revision(path, latest, 8.into()),
        Ok(false)
    );
    assert_eq!(store.revision(path), Some(latest));
    assert_eq!(
        store.edit_inspected_path_if_revision(path, latest, 9.into()),
        Ok(true)
    );
    assert_eq!(store.get(path), Some(&9.into()));
}

#[test]
fn inspection_redacts_vector_aliases_and_transitive_computed_paths_before_flush() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let initial = store.path("initial");
    assert!(store.set(initial, UiValue::Vec3([1.0, 2.0, 3.0])));
    let blueprint = parse_blueprint(
        r#"
        @fret(1)

        state position: Vec3 = initial
        template Main {
            text_input &editor {
                key: "editor";
                value <=> position.y
            }
        }
        "#,
    )
    .unwrap();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let node = tree.find_by_key(mount.root(), "editor").unwrap();
    let channel = mount.write_binding(node, "value").unwrap().path;
    let (base, _) = store.vector_projection(channel).unwrap();
    let [alias, downstream] = ["alias", "downstream"].map(|name| store.path(name));
    store
        .replace_computed([
            (alias, Some(CompiledExpr::Direct(channel))),
            (downstream, Some(CompiledExpr::Direct(alias))),
        ])
        .unwrap();
    assert_eq!(store.edit_inspected_path(channel, 8_i64.into()), Ok(true));
    store.flush(&mut tree);
    assert_eq!(store.get(base), Some(&UiValue::Vec3([1.0, 8.0, 3.0])));
    let info = store.inspect_path(channel).unwrap();
    assert_eq!(info.name, None);
    assert_eq!(info.dependencies, [base]);
    assert_eq!(info.dependents, [alias]);
    assert_eq!(info.value, InspectedValue::Public(&UiValue::F64(8.0)));
    assert_eq!(store.inspect_path(base).unwrap().dependents, [channel]);
    assert_eq!(store.get(downstream), Some(&UiValue::F64(8.0)));

    assert!(store.set_privacy(base, PathPrivacy::Secret));
    for path in [base, channel, alias, downstream] {
        let info = store.inspect_path(path).unwrap();
        assert!(store.is_diagnostic_redacted(path));
        assert_eq!(info.value, InspectedValue::Redacted);
        assert_eq!(info.revision, None);
        assert!(!info.writable);
        assert_eq!(
            store.edit_inspected_path(path, 9_i64.into()),
            Err(InspectionWriteError::Redacted)
        );
    }
    assert_eq!(
        store
            .inspect_paths(usize::MAX)
            .find(|(path, _, _)| *path == downstream),
        Some((downstream, "downstream", None))
    );

    store
        .replace_computed([(
            downstream,
            Some(CompiledExpr::literal(UiValue::F64(f64::NAN))),
        )])
        .unwrap();
    store.flush(&mut tree);
    assert_eq!(
        store.inspect_path(downstream).unwrap().value,
        InspectedValue::Public(&UiValue::Null)
    );
    assert!(store.is_diagnostic_redacted(PathId(u32::MAX)));
}

#[test]
fn asset_paths_have_their_own_origin_and_never_route_ui_writes() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let asset = store.path_with_origin("$asset::icon", PathOrigin::Token);
    assert_eq!(store.origin(asset), Some(PathOrigin::Asset));
    assert_eq!(store.path("$asset::icon"), asset);
    assert!(store.set(asset, "ready".into()));
    let action = UiAction::SetPath {
        source: root,
        surface: tree.surface_origin(root),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
        path: asset,
        mode: EditMode::Absolute("wrong".into()),
        reason: fret_core::ChangeReason::Programmatic,
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Programmatic,
    };
    tree.emit_action(action);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(asset).and_then(UiValue::as_str), Some("ready"));
}

#[test]
fn localizer_replacement_and_revision_both_invalidate() {
    struct Locale(Arc<AtomicU64>, &'static str, Direction);
    impl Localizer for Locale {
        fn revision(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
        fn locale(&self) -> &str {
            self.1
        }
        fn direction(&self) -> Direction {
            self.2
        }
        fn format(&self, _req: &L10nRequest<'_>, out: &mut String) -> bool {
            out.push_str(self.locale());
            true
        }
    }

    let mut tree = UiTree::new();
    let mut peer = UiTree::new();
    let mut store = DataStore::new();
    let title = store.path("title");
    let expr = CompiledExpr::compile_expr(r#"t("title")"#, |path| store.path(path)).unwrap();
    store.replace_computed([(title, Some(expr))]).unwrap();
    let revision = Arc::new(AtomicU64::new(0));
    store.set_localizer(Some(Box::new(Locale(
        revision.clone(),
        "en",
        Direction::Ltr,
    ))));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    store.set_localizer(Some(Box::new(Locale(
        revision.clone(),
        "ar",
        Direction::Rtl,
    ))));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(tree.root_locale(), Some("ar"));
    assert_eq!(tree.root_direction(), Direction::Rtl);
    assert_eq!(store.flush(&mut peer).derived_evaluated, 0);
    assert_eq!(
        (peer.root_locale(), peer.root_direction()),
        (Some("ar"), Direction::Rtl)
    );
    assert_eq!(store.get(title), Some(&UiValue::Str("ar".into())));

    revision.store(9, Ordering::Relaxed);
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(store.revision(PathId::LOCALE_REV), Some(3));
    assert_eq!(store.flush(&mut tree).derived_evaluated, 0);
    assert_eq!(store.localizer().unwrap().locale(), "ar");
    assert_eq!(store.localizer_mut().unwrap().revision(), 9);
    let localizer = store.take_localizer().unwrap();
    assert_eq!(localizer.direction(), Direction::Rtl);
    assert!(store.take_localizer().is_none());
    assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
    assert_eq!(
        (tree.root_locale(), tree.root_direction()),
        (None, Direction::Ltr)
    );
    assert_eq!(store.flush(&mut peer).derived_evaluated, 0);
    assert_eq!(
        (peer.root_locale(), peer.root_direction()),
        (None, Direction::Ltr)
    );
}
