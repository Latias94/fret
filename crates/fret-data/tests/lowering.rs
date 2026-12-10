use fret_core::{ChangeSource, EventKind, UiTree, layout::DisplayMode};
use fret_data::omega::OmegaBundle;
use fret_data::{
    DataStore, UiAction, UiValue, parse_blueprint, parse_blueprint_with_file_id,
    patch::mount_blueprint,
};
use fret_syntax::ast::{self, AstNode};

#[test]
fn document_keeps_literal_strings_and_utf8_spans() {
    let source = "@fret(1)\n// 東京\nexport component Main() { text &label(\"{literal} $money\") }";
    let blueprint = parse_blueprint_with_file_id(source, 17).unwrap();
    let authored = blueprint.declarations("component").next().unwrap();
    assert_eq!(authored.span.file_id, 17);
    assert_eq!(
        authored.span.start,
        source.find("export component").unwrap()
    );
    assert_eq!(
        blueprint.source_snapshot(17).unwrap().bytes(),
        source.as_bytes()
    );
    let module = ast::Module::cast(fret_syntax::parse(source).root()).unwrap();
    let component = module.components().next().unwrap();
    let node = ast::Node::cast(component.items().next().unwrap().syntax().clone()).unwrap();
    assert_eq!(
        node.syntax().range().start as usize,
        source.find("text &label").unwrap()
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let label = mounted.named_node("label").unwrap();
    assert_eq!(tree.children(mounted.root()), [label]);
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        "{literal} $money"
    );
}

#[test]
fn parser_rejects_missing_and_unsupported_revisions() {
    let component = "export component Main() { row }";
    assert!(parse_blueprint(component).is_err());
    let error = parse_blueprint(&format!("@fret(2)\n{component}")).unwrap_err();
    assert!(error.message.contains("unsupported grammar revision"));
}

#[test]
fn public_parts_forward_only_through_the_named_callee() {
    let source = r#"@fret(1)
component Leaf() { row as export part inner: Skin<Paint> }
component Middle() { Leaf() as export part middle = inner }
component Outer() { Middle() as export part surface = middle }
export component Main() {
    Outer &target() { override part surface { opacity: 0.25 } }
    Leaf &other()
}
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let target = mount.named_node("target").unwrap();
    let other = mount.named_node("other").unwrap();
    assert_eq!(tree.children(mount.root()), [target, other]);
    assert_eq!(tree.style(target).unwrap().opacity, 0.25);
    assert_eq!(tree.style(other).unwrap().opacity, 1.0);

    for invalid in [
        source.replace("middle = inner", "middle = missing"),
        source.replace(
            "row as export part inner: Skin<Paint>",
            "row as export part inner = missing: Skin<Paint>",
        ),
    ] {
        let error = parse_blueprint(&invalid).unwrap_err();
        assert!(error.message.starts_with("E412"), "{error}");
    }
}

#[test]
fn optional_public_endpoint_tracks_the_active_branch() {
    let source = r#"@fret(1)
extern readonly shown: Bool
component Leaf() {
    col {
        if shown { row as export part label: Skin<Paint> }
    }
}
component Outer() { Leaf() { export part title = label } }
export component Main() { Outer &outer() { override part title { opacity: 0.25 } } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let outer = mount.named_node("outer").unwrap();
    let endpoint = tree.children(outer)[0];
    assert_eq!(
        tree.style(endpoint).unwrap().display_mode,
        DisplayMode::None
    );
    assert!(store.set(shown, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(outer), [endpoint]);
    assert_eq!(
        tree.style(endpoint).unwrap().display_mode,
        DisplayMode::Auto
    );
    assert_eq!(tree.style(endpoint).unwrap().opacity, 0.25);
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(endpoint).unwrap().display_mode,
        DisplayMode::None
    );
}

#[test]
fn action_payload_arity_nullability_and_fault_isolation_are_distinct() {
    let source = r#"@fret(1)
action absent()
action nullable(String?)
action typed(String)
extern readonly payload: List<String>
export component Main() {
    state edited: Bool = false
    out changed: Bool = edited
    button &valid { on click => { emit absent(); emit nullable(null) } }
    button &invalid { on click => { set edited = true; emit absent(); emit typed(payload[0]) } }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let payload = store.path("payload");
    assert!(store.set(payload, UiValue::List([].into())));
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let valid = mounted.named_node("valid").unwrap();
    assert!(tree.trigger(valid, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::Trigger {
            action: absent,
            payload: None,
            tx: first,
            ..
        },
        UiAction::Trigger {
            action: nullable,
            payload: Some(UiValue::Null),
            tx: second,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert_eq!(first, second);
    assert_eq!(store.action_interner().resolve(*absent), Some("absent"));
    assert_eq!(store.action_interner().resolve(*nullable), Some("nullable"));

    let invalid = mounted.named_node("invalid").unwrap();
    assert!(tree.trigger(invalid, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: None, .. }] if *action == *absent),
        "{actions:?}"
    );
    assert_eq!(mounted.output("changed"), Some(&UiValue::Bool(true)));
}

#[test]
fn duplicate_host_action_keys_are_rejected() {
    let source = r#"@fret(1)
action empty() = "shared"
action payload(String?) = "shared"
export component Main() { row }
"#;
    let error = parse_blueprint(source).unwrap_err();
    assert!(
        error.message.contains("E207") && error.message.contains("shared"),
        "{error}"
    );
}

#[test]
fn known_action_payload_mismatches_fail_before_mount() {
    for call in [
        "absent(null)",
        "nullable()",
        "typed(null)",
        "typed(42)",
        "typed(ready)",
    ] {
        let source = format!(
            "@fret(1)\naction absent()\naction nullable(String?)\naction typed(String)\nstate ready: Bool = true\nexport component Main() {{ button {{ on click => emit {call} }} }}"
        );
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.starts_with("E20"), "{call}: {error}");
    }
}
