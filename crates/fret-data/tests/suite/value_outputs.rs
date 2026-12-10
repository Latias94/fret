use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue, ValueKind, parse_blueprint,
    patch::CustomTagSpec,
    schema::{
        OutputDescriptor, OutputOwner, OutputUse, OutputVisibility, PartSpec, PropSpec, PropType,
        TagDescriptor,
    },
};

const INSPECTOR: CustomTagSpec = CustomTagSpec::new("inspector", &[])
    .with_parts(&[PartSpec::required("entries").with_max_count(1)])
    .with_properties(&[PropSpec::new("rows", PropType::Value(ValueKind::List))])
    .with_authoring_descriptor(inspector_descriptor);

fn inspector_descriptor() -> TagDescriptor {
    let mut descriptor = INSPECTOR.descriptor("test-inspector", 1, "inspector");
    descriptor.outputs = vec![
        OutputDescriptor {
            key: "disabled".into(),
            source: "root".into(),
            owner: OutputOwner::Core,
            kind: "Bool".into(),
            visibility: OutputVisibility::Public,
            usage: OutputUse::Value,
        },
        OutputDescriptor {
            key: "rows".into(),
            source: "root".into(),
            owner: OutputOwner::Controller,
            kind: "List<String>".into(),
            visibility: OutputVisibility::Public,
            usage: OutputUse::Value,
        },
        OutputDescriptor {
            key: "value".into(),
            source: "entries".into(),
            owner: OutputOwner::Controller,
            kind: "String?".into(),
            visibility: OutputVisibility::Public,
            usage: OutputUse::Value,
        },
    ];
    descriptor
}

#[test]
fn custom_outputs_subscribe_to_root_and_named_part_properties() {
    let source = parse_blueprint(
        r#"@fret(1)
        extern locked: Bool
        extern caption: String
        extern entries: List<String>
        template Main {
            box {
                inspector &panel { key: "panel";
                    disabled: locked
                    rows: entries
                    text @part(entries) { value: caption }
                }
                text { key: "mirror"; value: &panel.value ?? "empty"; disabled: &panel.disabled }
                if (len(&panel.rows) > 1) { box { key: "multiple-entries" } }
            }
            box {
                inspector &panel {
                    disabled: false
                    text @part(entries) { value: "Other panel" }
                }
                text { key: "other"; value: &panel.value ?? "empty"; disabled: &panel.disabled }
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let locked = store.path("locked");
    let caption = store.path("caption");
    let entries = store.path("entries");
    assert!(store.set(locked, UiValue::Bool(false)));
    assert!(store.set(caption, UiValue::from("Before")));
    assert!(store.set(entries, UiValue::from(vec![UiValue::from("one")])));
    let mut mount = source
        .compile(&[INSPECTOR])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mirror = tree.find_by_key(mount.root(), "mirror").unwrap();
    let other = tree.find_by_key(mount.root(), "other").unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    assert!(tree.find_by_key(mount.root(), "multiple-entries").is_none());
    assert_eq!(
        mount.active_prop(&store, mirror, "value"),
        Some(UiValue::from("Before"))
    );
    assert_eq!(
        mount.active_prop(&store, mirror, "disabled"),
        Some(UiValue::Bool(false))
    );

    assert!(store.set(locked, UiValue::Bool(true)));
    assert!(store.set(caption, UiValue::from("After")));
    assert!(store.set(
        entries,
        UiValue::from(vec![UiValue::from("one"), UiValue::from("two")])
    ));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.find_by_key(mount.root(), "multiple-entries").is_some());
    assert_eq!(
        mount.active_prop(&store, mirror, "value"),
        Some(UiValue::from("After"))
    );
    assert_eq!(
        mount.active_prop(&store, mirror, "disabled"),
        Some(UiValue::Bool(true))
    );
    assert_eq!(
        mount.active_prop(&store, other, "value"),
        Some(UiValue::from("Other panel"))
    );
    assert_eq!(
        mount.active_prop(&store, other, "disabled"),
        Some(UiValue::Bool(false))
    );

    assert!(mount.publish_controller_output(&mut store, panel, "value", &UiValue::Null));
    assert!(!mount.publish_controller_output(&mut store, panel, "disabled", &UiValue::Bool(false)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        mount.active_prop(&store, mirror, "value"),
        Some(UiValue::from("empty"))
    );
    mount.unmount(&mut tree, &mut store);
    assert!(!mount.publish_controller_output(&mut store, panel, "value", &UiValue::from("Stale")));
}
