use std::sync::Arc;

use fret_core::{UiTree, layout::DisplayMode};
use fret_data::{
    DataSnapshot, DataStore, PathOrigin, PathPrivacy, UiValue, ValueKey, expr::CompiledExpr,
    parse_blueprint, patch::mount_blueprint,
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
    let source = r#"@fret(1)
extern readonly count: Int
extern readonly label: String
extern readonly visible: Bool
export component Main() {
    computed doubled: Int = count * 2
    text &count_label(f"{doubled}")
    if visible { text &conditional(label) }
}
"#;
    let mut saved = DataStore::new();
    for (name, value) in [
        ("count", 3.into()),
        ("label", "new label".into()),
        ("visible", true.into()),
        ("secret", "previously public".into()),
        ("ownership", 1.into()),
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
    assert!(store.set(ownership, 2.into()));
    let count = store.path("count");
    let visible = store.path("visible");
    store.path("label");
    assert!(store.set(count, 0.into()));
    assert!(store.set(visible, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let count_node = mount.named_node("count_label").unwrap();
    let conditional = mount.named_node("conditional").unwrap();
    let content = |tree: &UiTree, node| tree.text_content(node).unwrap().as_str().to_owned();
    assert_eq!(content(&tree, count_node), "0");
    assert_eq!(
        tree.style(conditional).unwrap().display_mode,
        DisplayMode::None
    );

    let snapshot = saved.snapshot();
    assert_eq!(store.hydrate(&snapshot), 3);
    assert_eq!(store.get(secret), Some(&"current secret".into()));
    assert_eq!(store.privacy(secret), Some(PathPrivacy::Secret));
    assert_eq!(store.revision(secret), secret_revision);
    assert_eq!(store.get(ownership), Some(&2.into()));
    assert_eq!(store.origin(ownership), Some(PathOrigin::Local));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(content(&tree, count_node), "6");
    assert_eq!(content(&tree, conditional), "new label");
    assert_eq!(
        tree.style(conditional).unwrap().display_mode,
        DisplayMode::Auto
    );
    let revision = store.value_revision();
    assert_eq!(store.hydrate(&snapshot), 0);
    assert_eq!(store.value_revision(), revision);
}

#[test]
fn snapshot_restores_public_sources_used_by_multiple_mounts() {
    let source = r#"@fret(1)
extern readonly count: Int = "pane.count"
extern readonly draft: String = "pane.draft"
export component Main() { text &status(f"{count}: {draft}") }
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.key::<i64>("pane.count");
    let draft = store.path("pane.draft");
    assert!(store.set_typed(count, 2));
    assert!(store.set(draft, "saved draft".into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let snapshot: DataSnapshot =
        serde_json::from_str(&serde_json::to_string(&store.snapshot()).unwrap()).unwrap();
    assert!(store.set(draft, "new draft".into()));
    assert_eq!(store.hydrate(&snapshot), 1);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.text_content(mount.named_node("status").unwrap())
            .unwrap()
            .as_str(),
        "2: saved draft"
    );
    mount.unmount(&mut tree, &mut store);

    let mut restored = DataStore::new();
    restored.path("different");
    assert_eq!(restored.hydrate(&snapshot), 2);
    assert_ne!(restored.find_path("pane.count"), Some(count.id()));
    let replacement = program
        .mount(&mut tree, &mut restored, "Main", Default::default())
        .unwrap();
    assert_eq!(
        tree.text_content(replacement.named_node("status").unwrap())
            .unwrap()
            .as_str(),
        "2: saved draft"
    );
}
