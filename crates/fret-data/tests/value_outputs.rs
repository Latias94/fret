use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::CustomTagSpec,
    schema::{OutputDescriptor, OutputOwner, OutputUse, OutputVisibility, PartSpec, TagDescriptor},
};

const INSPECTOR: CustomTagSpec = CustomTagSpec::new("inspector", &[])
    .with_parts(&[PartSpec::required("entries").with_max_count(1)])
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
fn custom_component_outputs_project_root_and_named_part_values() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly locked: Bool
extern readonly caption: String?
extern readonly entries: List<String>
component Inspector(locked: Bool = false, caption: String?, entries: List<String> = []) {
    out disabled: Bool = locked
    out rows: List<String> = entries
    out value: String? = caption
    inspector(disabled: locked) {
        text(caption ?? "") as part entries
    }
}
export component Main() {
    Inspector &panel(locked: locked, caption: caption, entries: entries)
    Inspector &other_panel(caption: "Other panel")
    text &mirror(&panel.value ?? "empty", disabled: &panel.disabled)
    text &other(&other_panel.value ?? "empty", disabled: &other_panel.disabled)
    if len(&panel.rows) > 1 { frame &multiple_entries }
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
    let mirror = mount.named_node("mirror").unwrap();
    let other = mount.named_node("other").unwrap();
    let multiple = mount.named_node("multiple_entries").unwrap();
    let content = |tree: &UiTree, node| tree.text_content(node).unwrap().as_str().to_owned();
    let disabled = |tree: &UiTree, node| {
        tree.pseudo_state(node)
            .contains(fret_core::PseudoState::DISABLED)
    };
    assert_eq!(
        tree.style(multiple).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );
    assert_eq!(content(&tree, mirror), "Before");
    assert!(!disabled(&tree, mirror));

    assert!(store.set(locked, UiValue::Bool(true)));
    assert!(store.set(caption, UiValue::from("After")));
    assert!(store.set(
        entries,
        UiValue::from(vec![UiValue::from("one"), UiValue::from("two")])
    ));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_ne!(
        tree.style(multiple).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );
    assert_eq!(content(&tree, mirror), "After");
    assert!(disabled(&tree, mirror));
    assert_eq!(content(&tree, other), "Other panel");
    assert!(!disabled(&tree, other));

    assert!(store.set(caption, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(content(&tree, mirror), "empty");
    let panel = mount.named_node("panel").unwrap();
    mount.unmount(&mut tree, &mut store);
    assert!(tree.kind(panel).is_none());
    assert!(tree.kind(mirror).is_none());
}
