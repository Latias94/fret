use fret_core::{ChangeSource, EventKind, UiAction, UiTree};
use fret_data::blueprint::{BlueprintManifest, parse_blueprint, parse_blueprint_with_file_id};
use fret_data::runtime::{BundleMountOptions, FretBundle};
use fret_data::{DataStore, UiValue};

fn action_names(manifest: &BlueprintManifest) -> Vec<&str> {
    let mut names: Vec<_> = manifest
        .actions
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn pure_calls_supply_payloads_to_static_actions() {
    let source = r#"@fret(1)
extern readonly enabled: Bool
action report(String) = "host.report"
fn choose(_: String) -> String = "host.save"
fn select(flag: Bool, selected: String, unused: String) -> String {
    let _ignored = unused
    let result = selected
    match (flag, result) { (true, name) => name, (false, _) => "host.fallback" }
}
export component Main() {
    button &run {
        on click => {
            emit report(choose("caption"))
            emit report(select(enabled, "host.select", "tooltip"))
        }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    assert_eq!(
        action_names(&module.manifest("Main").unwrap()),
        ["host.report"]
    );
    assert_eq!(action_names(&document), ["host.report"]);
    assert!(
        document
            .read_paths
            .iter()
            .any(|entry| entry.name == "enabled")
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let enabled = store.path("enabled");
    assert!(store.set(enabled, false.into()));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let run = mount.named_node("run").unwrap();
    for (value, expected) in [(true, "host.select"), (false, "host.fallback")] {
        assert!(store.set(enabled, value.into()));
        assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        let samples: Vec<_> = actions
            .iter()
            .map(|action| {
                let UiAction::Trigger {
                    action,
                    payload: Some(payload),
                    ..
                } = action
                else {
                    panic!("{action:?}");
                };
                assert_eq!(
                    store.action_interner().resolve(*action),
                    Some("host.report")
                );
                payload.as_str().unwrap()
            })
            .collect();
        assert_eq!(samples, ["host.save", expected]);
    }
}

#[test]
fn static_action_declarations_include_hidden_branches_and_preserve_source_spans() {
    let source = r#"@fret(1)
action declared() = "Declared"
action alternate(String) = "ui.alternate"
action fallback(String) = "ui.fallback"
action seed(String) = "ui.seed"
action supplied(String) = "ui.supplied"
action other(String) = "ui.other"
extern readonly mode: Bool = "host.mode"
component Leaf() {
    event opened(String)
    button { on click => emit self::opened("data.payload") }
}
component Form(label: String = "data.default") {
    row {
        Leaf() { on opened(value) => emit seed(value) }
        button {
            on click => {
                if mode { emit supplied(label) }
                else { emit alternate(label) }
                emit fallback(label)
            }
        }
        text(label)
    }
}
export component Main() {
    if false { Form(label: "data.argument") }
}
export component Other() {
    Form() { }
    button { on click => emit other("Other") }
}
"#;
    let blueprint = parse_blueprint_with_file_id(source, 27).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    let expected = [
        "Declared",
        "ui.alternate",
        "ui.fallback",
        "ui.other",
        "ui.seed",
        "ui.supplied",
    ];
    for manifest in [
        document,
        module.manifest("Main").unwrap(),
        module.manifest("Other").unwrap(),
    ] {
        assert_eq!(action_names(&manifest), expected);
        for entry in &manifest.actions {
            assert_eq!(entry.span.file_id, 27);
            let lexeme = &source[entry.span.start..entry.span.start + entry.span.len];
            assert!(
                lexeme.contains(entry.name.as_str()),
                "{entry:?} at {lexeme}"
            );
            assert!(module.action_descriptor(&entry.name).is_some());
        }
    }
}

#[test]
fn a_component_selected_as_the_entry_resolves_its_payload_defaults() {
    let source = r#"@fret(1)
action save(String) = "ui.save"
export component Panel(label: String = "ui.seed") {
    button &save { on click => emit save(label) }
}
export component Main() { Panel &save(label: "ui.caller") }
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    for (entry, expected) in [("Panel", "ui.seed"), ("Main", "ui.caller")] {
        assert_eq!(action_names(&module.manifest(entry).unwrap()), ["ui.save"]);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = module
            .mount(&mut tree, &mut store, entry, Default::default())
            .unwrap();
        let node = mount.named_node("save").unwrap();
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(value), .. }]
            if store.action_interner().resolve(*action) == Some("ui.save") && value.as_str() == Some(expected))
        );
    }
}

#[test]
fn whole_document_actions_include_main_at_the_root_and_as_a_callee() {
    let source = parse_blueprint(
        r#"@fret(1)
action entry() = "ui.entry"
action caller() = "ui.caller"
export component Main() { button { on click => emit entry() } }
export component Caller() {
    Main()
    button { on click => emit caller() }
}
"#,
    )
    .unwrap();
    let document = source.extract_manifest().unwrap();
    assert_eq!(action_names(&document), ["ui.caller", "ui.entry"]);
    let module = source.compile(&[]).unwrap();
    for entry in ["Main", "Caller"] {
        let manifest = module.manifest(entry).unwrap();
        assert_eq!(action_names(&manifest), ["ui.caller", "ui.entry"]);
        assert_eq!(manifest.templates.len(), 1);
        assert_eq!(manifest.templates[0].name, entry);
    }
}

#[test]
fn slot_exports_use_the_projecting_call_and_slot_content_keeps_caller_values() {
    let source = r#"@fret(1)
action caller(String) = "ui.caller"
action default_slot(String) = "ui.default_slot"
action projected(String) = "ui.projected"
action slot_fallback(String) = "ui.slot_fallback"
component Shell(value: String) {
    row {
        slot footer(value: value)
        slot(value: "default")
        slot fallback(value: "fallback") {
            button &fallback { on click => emit slot_fallback("fallback") }
        }
    }
}
component Wrapper(label: String) {
    col {
        Shell(value: "projected") {
            fill footer(value: projected_value) {
                button { on click => emit projected(projected_value) }
                button { on click => emit caller(label) }
            }
            fill(value: default_value) {
                button { on click => emit default_slot(default_value) }
            }
        }
        Shell(value: "other_call") {
            fill footer(value: _) { text(label) }
            fill(value: _) { text("Other") }
            fill fallback(value: _) { row }
        }
    }
}
export component Main() { Wrapper &wrapper(label: "caller") }
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let expected = [
        "ui.caller",
        "ui.default_slot",
        "ui.projected",
        "ui.slot_fallback",
    ];
    assert_eq!(
        action_names(&blueprint.extract_manifest().unwrap()),
        expected
    );
    let module = blueprint.compile(&[]).unwrap();
    let manifest = module.manifest("Main").unwrap();
    assert_eq!(action_names(&manifest), expected);
    let projected = manifest
        .actions
        .iter()
        .find(|entry| entry.name == "ui.projected")
        .unwrap();
    assert!(
        source[projected.span.start..projected.span.start + projected.span.len]
            .contains(r#""ui.projected""#)
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let wrapper = mount.named_node("wrapper").unwrap();
    let [first, second] = tree.children(wrapper) else {
        panic!("expected two shell instances")
    };
    let [projected, caller, default_slot, fallback] = tree.children(*first) else {
        panic!("expected two footer buttons, one default button, and one fallback button")
    };
    assert_eq!(tree.children(*second).len(), 3);
    for (node, action_name, value) in [
        (*projected, "ui.projected", "projected"),
        (*caller, "ui.caller", "caller"),
        (*default_slot, "ui.default_slot", "default"),
        (*fallback, "ui.slot_fallback", "fallback"),
    ] {
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(payload), .. }]
            if store.action_interner().resolve(*action) == Some(action_name) && payload.as_str() == Some(value)),
            "{action_name}: {actions:?}"
        );
    }
}

#[test]
fn unnamed_slot_bindings_reach_a_bare_component_emit() {
    let source = r#"@fret(1)
context heading: String = "fallback"
action report(String) = "ui.report"
component Shell() { col { slot } }
component Choice(label: String) {
    event chosen(String)
    button(key: "choose") { on click => emit chosen(label) }
}
export component Main() {
    Shell() {
        let label: String = "projected"
        provide heading: label
        consume heading as caption
        Choice(label: caption) { on chosen(value) => emit report(value) }
    }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let choose = tree.find_by_key(mount.root(), "choose").unwrap();
    assert!(tree.trigger(choose, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(payload), .. }]
        if store.action_interner().resolve(*action) == Some("ui.report")
            && payload == &UiValue::from("projected")),
        "{actions:?}"
    );
}

#[test]
fn nested_slots_and_component_events_preserve_typed_payload_arguments() {
    let source = r#"@fret(1)
action publish(value: String) = "ui.projected"
component Projector() {
    slot inner(value: "projected")
}
component Wrapper() {
    Projector() {
        fill inner(value: callback) {
            slot outer(handler: callback)
        }
    }
}
component Forward(value: String) {
    event opened(String)
    button { on click => emit self::opened(value) }
}
export component Main() {
    col &content {
        Wrapper() {
            fill outer(handler: value) {
                Forward(value: value) { on opened(payload) => emit publish(value: payload) }
            }
        }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    for manifest in [document, module.manifest("Main").unwrap()] {
        assert_eq!(action_names(&manifest), ["ui.projected"]);
        assert!(manifest.read_paths.is_empty(), "{:?}", manifest.read_paths);
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let content = mount.named_node("content").unwrap();
    let &[open] = tree.children(content) else {
        panic!("expected the nested slot's button")
    };
    assert!(tree.trigger(open, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(payload), .. }]
        if store.action_interner().resolve(*action) == Some("ui.projected")
            && payload.as_object().and_then(|fields| fields.get("value")) == Some(&UiValue::from("projected")))
    );
}

#[test]
fn hidden_static_action_is_bound_only_by_the_host_bus() {
    let source = r#"@fret(1)
extern readonly caption: String = "host.caption"
action save() = "editor.save"
component Form() {
    button { on click => emit save(); text(caption) }
}
export component Main() { if false { Form() } }
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let manifest = blueprint.extract_manifest().unwrap();
    assert_eq!(action_names(&manifest), ["editor.save"]);
    assert_eq!(manifest.read_paths.len(), 1);
    assert_eq!(manifest.read_paths[0].name, "host.caption");
    assert!(manifest.write_paths.is_empty());
    let module = blueprint.compile(&[]).unwrap();
    let descriptor = module.action_descriptor("editor.save").unwrap();
    let bundle = FretBundle::compile_single_module(source).unwrap();
    for admitted in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let caption = store.path("host.caption");
        assert!(store.set(caption, "Edit".into()));
        let actions = if admitted { &["editor.save"][..] } else { &[] };
        let mount = bundle
            .mount(
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    extern_paths: &[caption],
                    actions,
                    ..Default::default()
                },
            )
            .unwrap();
        let action = mount.action(descriptor.action_id);
        assert_eq!(action.is_some(), admitted);
        if let Some(action) = action {
            assert_eq!(store.action_interner().resolve(action), Some("editor.save"));
        }
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn compiled_document_includes_the_static_host_bus_and_globals() {
    let source = r#"@fret(1)
action other_open() = "other.open"
action control_open(String) = "control.open"
extern readonly host_caption: String = "host.caption"
component Control(label: String = "default") {
    button {
        on click => emit control_open(label)
        text(host_caption)
    }
}
export component Main() { Control(label: "override") }
export component Other() { button { on click => emit other_open(); text("Auxiliary") } }
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let expected = ["control.open", "other.open"];
    assert_eq!(action_names(&module.manifest("Main").unwrap()), expected);
    let document = module.manifest_all().unwrap();
    assert_eq!(action_names(&document), expected);
    assert!(
        document
            .read_paths
            .iter()
            .any(|path| path.name == "host.caption")
    );
    assert!(document.write_paths.is_empty());
    for name in expected {
        assert!(module.action_descriptor(name).is_some());
    }
}
