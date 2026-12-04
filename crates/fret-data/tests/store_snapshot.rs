use std::sync::Arc;

use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_data::{
    DataSnapshot, DataStore, MountId, PathOrigin, PathPrivacy, UiValue, ValueKey, VirtualRowPool,
    expr::CompiledExpr, parse_blueprint, patch::mount_blueprint,
};

#[test]
fn snapshot_round_trips_public_sources_by_name() {
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let row = UiValue::Object(Arc::new(
        [
            ("id".into(), 17_i64.into()),
            ("label".into(), "first".into()),
        ]
        .into(),
    ));
    let list = UiValue::from(vec![row]);
    assert!(store.set(rows, list.clone()));
    let projection = store
        .project_row(rows, "id", &ValueKey::I64(17), 0, "label")
        .unwrap();
    assert_eq!(store.get(projection), Some(&"first".into()));

    let filter = store.path_with_origin("ui.filter", PathOrigin::Local);
    assert!(store.set(filter, "active".into()));
    let empty = store.path("empty");
    assert!(!store.set(empty, UiValue::Null));
    store.path("uninitialized");
    let token = store.path("$accent");
    assert!(store.set(token, "theme-only-data".into()));
    let computed = store.path("calculated");
    store
        .replace_computed([(computed, Some(CompiledExpr::Direct(filter)))])
        .unwrap();
    store.flush(&mut UiTree::new());
    assert_eq!(store.get(computed), Some(&"active".into()));

    for (name, origin) in [
        ("secret.host", PathOrigin::Host),
        ("secret.local", PathOrigin::Local),
    ] {
        let path = store.path_with_origin(name, origin);
        assert!(store.set(path, "private-data".into()));
        assert!(store.set_privacy(path, PathPrivacy::Secret));
    }

    let snapshot = store.snapshot();
    let json = serde_json::to_string(&snapshot).unwrap();
    for excluded in [
        "secret.",
        "private-data",
        "theme-only-data",
        "calculated",
        "uninitialized",
    ] {
        assert!(!json.contains(excluded), "{excluded}");
    }
    assert_eq!(json.matches("first").count(), 1);
    let decoded: DataSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, snapshot);
    let binary = bincode::serialize(&snapshot).unwrap();
    assert_eq!(
        bincode::deserialize::<DataSnapshot>(&binary).unwrap(),
        snapshot
    );

    let mut restored = DataStore::new();
    restored.path("other");
    restored.hydrate(&decoded);
    let restored_rows = restored.find_path("rows").unwrap();
    let restored_filter = restored.find_path("ui.filter").unwrap();
    assert_ne!(restored_rows, rows);
    assert_eq!(restored.get(restored_rows), Some(&list));
    assert_eq!(restored.origin(restored_rows), Some(PathOrigin::Host));
    assert_eq!(restored.get(restored_filter), Some(&"active".into()));
    assert_eq!(restored.origin(restored_filter), Some(PathOrigin::Local));
    assert_eq!(restored.privacy(restored_filter), Some(PathPrivacy::Public));
    let restored_empty = restored.find_path("empty").unwrap();
    restored.set_default(restored_empty, "unset".into());
    assert_eq!(restored.get(restored_empty), Some(&UiValue::Null));
    assert_eq!(restored.snapshot(), snapshot);
}

#[test]
fn hydration_preserves_destination_privacy_and_notifies_mount_readers() {
    let source = r#"
        @fret(1)

        extern readonly limit: Int = "limit"
        state count: Int = 0
        computed doubled: Value = count * 2
        template Main {
            text &count {
                key: "count";
                value: doubled
            }
            if (visible) {
                text &label {
                    key: "label";
                    value: label
                }
            }
        }
    "#;
    let namespace = MountId("hydration".into());
    let mut saved = DataStore::new();
    let saved_count = saved.path_with_origin(&namespace.qualify("count"), PathOrigin::Local);
    assert!(saved.set(saved_count, 3_i64.into()));
    for (name, value) in [
        ("limit", "wrong type".into()),
        ("label", "new label".into()),
        ("visible", true.into()),
        ("secret", "previously public".into()),
        ("ownership", 1_i64.into()),
    ] {
        let path = saved.path(name);
        assert!(saved.set(path, value));
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let secret = store.path("secret");
    assert!(store.set_privacy(secret, PathPrivacy::Secret));
    assert!(store.set(secret, "current secret".into()));
    let secret_revision = store.revision(secret);
    let ownership = store.path_with_origin("ownership", PathOrigin::Local);
    assert!(store.set(ownership, 2_i64.into()));
    let limit = store.path("limit");
    assert!(store.set(limit, 10_i64.into()));
    let visible = store.path("visible");
    assert!(store.set(visible, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        Some(namespace),
    )
    .unwrap();
    let root = mount.root();
    let count = tree.find_by_key(root, "count").unwrap();
    assert!(tree.find_by_key(root, "label").is_none());
    assert_eq!(tree.kind(count), Some(&NodeKind::Text("0".into())));

    let snapshot = saved.snapshot();
    assert_eq!(store.hydrate(&snapshot), 3);
    assert_eq!(store.get(secret), Some(&"current secret".into()));
    assert_eq!(store.privacy(secret), Some(PathPrivacy::Secret));
    assert_eq!(store.revision(secret), secret_revision);
    assert_eq!(store.get(ownership), Some(&2_i64.into()));
    assert_eq!(store.origin(ownership), Some(PathOrigin::Local));
    assert_eq!(store.get(limit), Some(&10_i64.into()));

    mount.flush(&mut tree, &mut store).unwrap();
    let label = tree.find_by_key(root, "label").unwrap();
    assert_eq!(tree.kind(count), Some(&NodeKind::Text("6".into())));
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("new label".into())));
    let revision = store.value_revision();
    assert_eq!(store.hydrate(&snapshot), 0);
    assert_eq!(store.value_revision(), revision);
}

#[test]
fn snapshot_restores_mount_state_and_only_matching_live_instance_names() {
    let source = r#"
        @fret(1)

        state count: Int = 0
        template Main {
            state draft: String = "initial"
            text {
                value: f"{count}: {draft}"
            }
        }
    "#;
    let namespace = MountId("pane".into());
    let count_name = namespace.qualify("count");
    let mount_pane = |tree: &mut UiTree, store: &mut DataStore| {
        mount_blueprint(
            tree,
            store,
            parse_blueprint(source).unwrap(),
            "Main",
            Some(namespace.clone()),
        )
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_pane(&mut tree, &mut store);
    let count = store.find_path(&count_name).unwrap();
    let draft = mount.local_path(mount.root_instance(), "draft").unwrap();
    let draft_name = store.resolve_path(draft).unwrap().to_owned();
    assert!(store.set(count, 2_i64.into()));
    assert!(store.set(draft, "saved draft".into()));
    let json = serde_json::to_string(&store.snapshot()).unwrap();
    assert!(json.contains(&draft_name));
    let snapshot: DataSnapshot = serde_json::from_str(&json).unwrap();

    assert!(store.set(draft, "new draft".into()));
    store.hydrate(&snapshot);
    mount.flush(&mut tree, &mut store).unwrap();
    let label = tree.children(mount.root())[0];
    assert_eq!(
        tree.kind(label),
        Some(&NodeKind::Text("2: saved draft".into()))
    );

    drop(mount);
    assert_eq!(store.snapshot(), DataSnapshot::default());
    store.hydrate(&snapshot);
    assert_eq!(store.find_path(&draft_name), None);
    assert_eq!(store.find_path(&count_name), None);

    let mut replacement = mount_pane(&mut tree, &mut store);
    store.hydrate(&snapshot);
    replacement.flush(&mut tree, &mut store).unwrap();
    let label = tree.children(replacement.root())[0];
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("2: initial".into())));
    assert_eq!(store.find_path(&draft_name), None);
}

#[test]
fn pooled_visual_links_follow_the_new_key_after_recycling() {
    use fret_core::PseudoState;

    let module = parse_blueprint(
        r#"
        @fret(1)

        template Row {
            state selected: Bool = false
            box &source {
                key: "source";
                selected: selected
                text &decoration @visual-from(&source, selected, hover) {
                    key: "decoration";
                    value: "Mark"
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
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 1, ["selected"]);
    pool.reconcile(&mut tree, &mut store, root, [("old", &[true.into()][..])])
        .unwrap();
    pool.flush(&mut tree, &mut store).unwrap();
    let source = tree.find_by_key(root, "source").unwrap();
    let target = tree.find_by_key(root, "decoration").unwrap();
    assert_eq!(
        tree.state_attr(target, "data-visual-selected"),
        Some("true")
    );
    pool.reconcile(&mut tree, &mut store, root, [("new", &[false.into()][..])])
        .unwrap();
    pool.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.find_by_key(root, "decoration"), Some(target));
    assert_eq!(tree.state_attr(target, "data-visual-selected"), None);
    tree.set_pseudo_state(source, PseudoState::HOVERED, true);
    assert_eq!(tree.state_attr(target, "data-visual-hover"), Some("true"));
    pool.reconcile(&mut tree, &mut store, root, std::iter::empty())
        .unwrap();
    tree.set_pseudo_state(source, PseudoState::HOVERED, true);
    assert_eq!(tree.state_attr(target, "data-visual-hover"), None);
}

#[test]
fn invalid_first_row_leaves_the_unassigned_slot_without_visual_links() {
    use fret_core::{NodeKind, NodeStyle, PseudoState};
    use fret_data::patch::{VirtualRowPool, VirtualRowPoolError};

    let module = parse_blueprint(
        r#"
        @fret(1)

        template Row {
            state selected: Bool = true
            box &source {
                key: "source";
                selected: selected
                box &decoration @visual-from(&source, selected) { key: "decoration"; }
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 1, ["selected"]);
    assert!(matches!(
        pool.reconcile(&mut tree, &mut store, root, [("bad", &["invalid".into()][..])]),
        Err(VirtualRowPoolError::InvalidValue(field)) if field == "selected"
    ));
    let source = tree.find_by_key(root, "source").unwrap();
    let target = tree.find_by_key(root, "decoration").unwrap();
    let attr = "data-visual-selected";
    assert_eq!(tree.state_attr(target, attr), None);
    tree.set_pseudo_state(source, PseudoState::SELECTED, true);
    assert_eq!(tree.state_attr(target, attr), None);

    pool.reconcile(&mut tree, &mut store, root, [("valid", &[true.into()][..])])
        .unwrap();
    assert_eq!(tree.find_by_key(root, "decoration"), Some(target));
    assert_eq!(tree.state_attr(target, attr), Some("true"));
}

#[test]
fn recycled_row_sources_are_excluded_from_capture_and_hydration() {
    let module = parse_blueprint(
        r#"@fret(1)
template Row { state title: String = ""; text { value: title } }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 1, ["title"]);
    pool.reconcile(
        &mut tree,
        &mut store,
        root,
        [("first", &["old row".into()][..])],
    )
    .unwrap();
    let path = pool.row_path(&"first", "title").unwrap();
    assert_eq!(store.get(path), Some(&"old row".into()));
    let captured = store.snapshot();
    let mut incoming = DataStore::new();
    let saved = incoming.path_with_origin(store.resolve_path(path).unwrap(), PathOrigin::Local);
    assert!(incoming.set(saved, "saved under the same name".into()));

    pool.reconcile(
        &mut tree,
        &mut store,
        root,
        [("second", &["new row".into()][..])],
    )
    .unwrap();
    assert_eq!(pool.row_path(&"second", "title"), Some(path));
    assert_eq!(store.hydrate(&incoming.snapshot()), 0);
    assert_eq!(store.get(path), Some(&"new row".into()));
    assert_eq!(captured, DataSnapshot::default());
}
