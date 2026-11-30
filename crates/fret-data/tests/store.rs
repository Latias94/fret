use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use fret_core::{
    ActionId, ChangeSource, CommitPolicy, DirtyFlags, EditMode, EditPhase, NodeKind, NodeStyle,
    UiAction, UiTree, ValueEdit, WriteBinding, layout::Direction,
};
use fret_data::{
    DataStore, MountId, PathId, PathOrigin, UiValue,
    expr::CompiledExpr,
    i18n::{L10nRequest, Localizer},
    store::{FlushStats, StoreError},
};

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
fn removing_bindings_repairs_pending_work_and_reverse_indices() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("label");
    let nodes = [(); 3].map(|_| tree.spawn(NodeKind::Text("".into()), NodeStyle::default()));
    let [first, kept, last] = nodes;
    let selected = Arc::new(CompiledExpr::compile_expr("label == 'three'", |_| path).unwrap());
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
    store.replace_bindings(&tree, first, Vec::new());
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
    assert!(tree.style(node).unwrap().focusable);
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
                store.replace_bindings(&tree, node, [("focusable".into(), Arc::new(expr), None)]);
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
            .position(|&id| tree.style(id).unwrap().focusable)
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
        path,
        mode: EditMode::Absolute(value),
        phase,
        source_kind: ChangeSource::Keyboard,
    };
    let host_edit = edit(host.id(), UiValue::I64(42), EditPhase::Live);
    let host_cancel = edit(host.id(), UiValue::Null, EditPhase::Cancel);
    let trigger = UiAction::Trigger {
        source: node,
        action: ActionId(0),
        source_kind: ChangeSource::Keyboard,
    };
    for action in [
        edit(local, UiValue::Null, EditPhase::Cancel),
        host_cancel.clone(),
        edit(local, UiValue::Null, EditPhase::Live),
        edit(local, UiValue::I64(8), EditPhase::Cancel),
        host_edit.clone(),
        edit(token, UiValue::Bool(true), EditPhase::Live),
        trigger.clone(),
    ] {
        tree.emit_action(action);
    }
    assert_eq!(
        store.drain_actions(&mut tree),
        [host_cancel, host_edit, trigger]
    );
    assert!(store.drain_actions(&mut tree).is_empty());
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
        assert!(store.drain_actions(tree).is_empty());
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
    let expr = CompiledExpr::compile_expr("t('title')", |path| store.path(path)).unwrap();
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
    store.set_localizer(None);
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
