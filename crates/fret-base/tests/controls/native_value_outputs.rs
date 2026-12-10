use crate::fixture::find_by_key;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, WriteOutcome, WriteRejection};
use fret_core::{ChangeSource, SeatId, UiTree};
use fret_data::{DataStore, UiValue, parse_blueprint};

#[test]
fn native_outputs_follow_controller_defaults_and_local_commits() {
    let source = r#"@fret(1)
export component Selection() {
    out checked: Bool = &inner.value
    switch &inner(default_value: true) {
        row(key: "authored-trigger") as export part trigger
    }
}
export component Main() {
    switch &implicit {
        row(key: "implicit-trigger") as export part trigger
    }
    Selection &authored
    row(key: "implicit-view", disabled: &implicit.value)
    row(key: "authored-view", disabled: &authored.checked)
    if &implicit.value {
        row(key: "enabled-content")
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::default();
    let mut base = BaseRuntime::default();
    let mut mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let implicit_view = find_by_key(&tree, &store, &mount, root, "implicit-view").unwrap();
    let authored_view = find_by_key(&tree, &store, &mount, root, "authored-view").unwrap();
    assert_eq!(
        mount.active_prop(&store, implicit_view, "disabled"),
        Some(UiValue::Bool(false))
    );
    assert_eq!(
        mount.active_prop(&store, authored_view, "disabled"),
        Some(UiValue::Bool(true))
    );
    assert!(find_by_key(&tree, &store, &mount, root, "enabled-content").is_none());

    for key in ["implicit-trigger", "authored-trigger"] {
        let target = find_by_key(&tree, &store, &mount, root, key).unwrap();
        base.handle(
            &mut tree,
            &mut store,
            root,
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Activate,
            },
        );
    }
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        mount.active_prop(&store, implicit_view, "disabled"),
        Some(UiValue::Bool(true))
    );
    assert_eq!(
        mount.active_prop(&store, authored_view, "disabled"),
        Some(UiValue::Bool(false))
    );
    assert!(find_by_key(&tree, &store, &mount, root, "enabled-content").is_some());

    let reload = source.replace(
        "row(key: \"enabled-content\")",
        "row(key: \"reloaded-content\")",
    );
    base.reload(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reload).unwrap(),
    )
    .unwrap();
    assert!(find_by_key(&tree, &store, &mount, root, "reloaded-content").is_some());
    assert_eq!(
        mount.active_prop(&store, authored_view, "disabled"),
        Some(UiValue::Bool(false))
    );

    base.hard_reset_mount_state(&mut tree, &mut store, &mut mount)
        .unwrap();
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(find_by_key(&tree, &store, &mount, root, "reloaded-content").is_none());
    assert_eq!(
        mount.active_prop(&store, authored_view, "disabled"),
        Some(UiValue::Bool(true))
    );
}

#[test]
fn native_output_uses_accepted_receipts_and_external_values() {
    let source = parse_blueprint(
        r#"@fret(1)
extern enabled: Bool
export component Main() {
    switch &control(value <=> enabled) {
        row(key: "trigger") as export part trigger
    }
    row(key: "mirror", disabled: &control.value)
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("enabled");
    assert!(store.set(value, UiValue::Bool(false)));
    let mut base = BaseRuntime::default();
    let mut mount = base
        .mount(&mut tree, &mut store, source, "Main", Default::default())
        .unwrap();
    let surface = mount.root();
    let mirror = find_by_key(&tree, &store, &mount, surface, "mirror").unwrap();
    let target = find_by_key(&tree, &store, &mount, surface, "trigger").unwrap();
    let activate = |base: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore| {
        base.handle(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source: ChangeSource::Keyboard,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Activate,
            },
        )
        .unwrap()
    };
    let rejected = activate(&mut base, &mut tree, &mut store);
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        mount.active_prop(&store, mirror, "disabled"),
        Some(UiValue::Bool(false))
    );
    assert!(base.acknowledge_write(
        &mut tree,
        &mut store,
        rejected,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked".into(),
            message: "Locked".into()
        }),
    ));
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        mount.active_prop(&store, mirror, "disabled"),
        Some(UiValue::Bool(false))
    );

    let accepted = activate(&mut base, &mut tree, &mut store);
    let revision = store.revision(value).unwrap() + 1;
    assert!(base.acknowledge_write(
        &mut tree,
        &mut store,
        accepted,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision
        },
    ));
    base.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        mount.active_prop(&store, mirror, "disabled"),
        Some(UiValue::Bool(true))
    );
    assert_eq!(store.get(value), Some(&UiValue::Bool(false)));

    for enabled in [true, false] {
        assert!(store.set(value, UiValue::Bool(enabled)));
        base.flush(&mut tree, &mut store, &mut mount).unwrap();
        assert_eq!(
            mount.active_prop(&store, mirror, "disabled"),
            Some(UiValue::Bool(enabled))
        );
    }
}
