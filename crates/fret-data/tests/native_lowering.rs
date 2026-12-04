use fret_core::{ChangeSource, EventKind, UiTree};
use fret_data::patch::mount_blueprint;
use fret_data::{
    DataStore, UiAction, UiValue, parse_native_blueprint, parse_native_blueprint_with_file_id,
};

#[test]
fn native_document_keeps_literal_strings_and_utf8_spans() {
    let source = "@fret(1)\n// 東京\ntemplate Main { text &label { key: \"label\"; value: \"{literal} $money\"; } }";
    let blueprint = parse_native_blueprint_with_file_id(source, 17).unwrap();
    let authored = &blueprint.declarations[0].children[0];
    assert_eq!(authored.span.file_id, 17);
    assert_eq!(authored.span.start, source.find("text &label").unwrap());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let label = tree.children(mounted.root())[0];
    assert_eq!(tree.key(label), Some("label"));
    assert_eq!(
        mounted.active_prop(&store, label, "value"),
        Some(UiValue::from("{literal} $money"))
    );
}

#[test]
fn nested_predicates_emit_only_authored_rules_and_expand_inline_padding() {
    let blueprint = parse_native_blueprint(
        r#"
@fret(1)
layer components {
    style (.pill) {
        .compact { padding-inline: 3px; }
        .warm { opacity: 0.5; }
    }
}
template Main { box { class: "pill compact warm"; } }
"#,
    )
    .unwrap();
    let rules: Vec<_> = blueprint.declarations("style").collect();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].children[0].tag, "padding-start");
    assert_eq!(rules[0].children[1].tag, "padding-end");
    assert_eq!(rules[0].children[0].span, rules[0].children[1].span);
}

#[test]
fn native_document_rejects_legacy_source_and_unknown_versions() {
    assert!(parse_native_blueprint("template Main { box; }").is_err());
    let error = parse_native_blueprint("@fret(2)\ntemplate Main { box; }").unwrap_err();
    assert!(error.message.contains("unsupported grammar revision"));
}

#[test]
fn public_parts_forward_only_through_the_named_callee() {
    let source = r#"@fret(1)
style (Outer::part(button)) { opacity: 0.25; }
template Leaf { box &endpoint @part(private) export @part(inner); }
template Middle { Leaf export @part(middle = inner); }
template Outer { Middle export @part(button = middle); }
template Main { Outer; Leaf &other; }
"#;
    let blueprint = parse_native_blueprint(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let nodes = tree.children(mounted.root());
    assert_eq!(nodes.len(), 2);
    assert_eq!(
        mounted.active_prop(&store, nodes[0], "opacity"),
        Some(UiValue::F64(0.25))
    );
    assert_eq!(mounted.active_prop(&store, nodes[1], "opacity"), None);

    for (invalid, diagnostic) in [
        (
            source.replace("middle = inner", "middle = private"),
            "not public on this callee",
        ),
        (
            source.replace(
                "Leaf export @part(middle = inner);",
                "Leaf export @part(middle = inner); Leaf export @part(middle = inner);",
            ),
            "duplicate",
        ),
        (
            source.replace("export @part(inner);", "export @part(inner = missing);"),
            "direct public endpoint cannot forward",
        ),
    ] {
        let error = parse_native_blueprint(&invalid)
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error:?}");
    }
}

#[test]
fn optional_public_endpoint_tracks_the_active_branch() {
    let source = r#"@fret(1)
state shown: Bool = false
style (Outer::part(title)) { opacity: 0.25; }
template Leaf {
    if (shown) { box &label @part(private) export @part(label) { key: "label" } }
}
template Outer { Leaf export @part(title = label); }
template Main { Outer; }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let path = store
        .find_path(&mounted.namespace().qualify("shown"))
        .unwrap();
    assert!(tree.find_by_key(mounted.root(), "label").is_none());
    assert!(store.set(path, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let endpoint = tree.find_by_key(mounted.root(), "label").unwrap();
    assert_eq!(
        mounted.active_prop(&store, endpoint, "opacity"),
        Some(0.25.into())
    );
    assert!(store.set(path, false.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(!mounted.is_live_node(endpoint));
    assert!(tree.find_by_key(mounted.root(), "label").is_none());
}

#[test]
fn action_payload_arity_nullability_and_transaction_are_distinct() {
    let blueprint = parse_native_blueprint(
        r#"@fret(1)
action absent()
action nullable(String?)
action typed(String)
state payload: String? = null
state edited: Bool = false
template Main {
    button &valid { key: "valid"; on click => { emit absent(); emit nullable(null); } }
    button &invalid { key: "invalid"; on click => { set edited = true; emit absent(); emit typed(payload); } }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let valid = tree.find_by_key(mounted.root(), "valid").unwrap();
    assert!(tree.trigger(valid, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store.drain_actions(&mut tree);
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
    let invalid = tree.find_by_key(mounted.root(), "invalid").unwrap();
    assert!(tree.trigger(invalid, &EventKind::Click, ChangeSource::Programmatic));
    assert!(store.drain_actions(&mut tree).is_empty());
    let edited = store
        .find_path(&mounted.namespace().qualify("edited"))
        .unwrap();
    assert_eq!(store.get(edited), Some(&UiValue::Bool(false)));
}

#[test]
fn incompatible_action_aliases_and_host_read_after_write_are_rejected() {
    let alias = r#"@fret(1)
action empty() = "shared"
action payload(String?) = "shared"
template Main { box; }
"#;
    assert!(
        parse_native_blueprint(alias)
            .unwrap_err()
            .message
            .contains("incompatible signatures")
    );
    let codec_alias = r#"@fret(1)
action px(Length) = "shared" @codec("logical-px")
action text(Length) = "shared" @codec("length-text")
template Main { box; }
"#;
    assert!(
        parse_native_blueprint(codec_alias)
            .unwrap_err()
            .message
            .contains("incompatible signatures")
    );
    let read = r#"@fret(1)
extern first: String = "host.value"
extern second: String = "host.value"
action report(String)
template Main {
    button { on click => { emit write_intent(first, "new"); emit report(second); } }
}
"#;
    let error = parse_native_blueprint(read)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(
        error.message.contains("reads a host path after writing it"),
        "{error:?}"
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
            "@fret(1)\naction absent()\naction nullable(String?)\naction typed(String)\nstate ready: Bool = true\n\
             template Main {{ button {{ on click => emit {call}; }} }}"
        );
        let error = parse_native_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(
            error.message.contains("action payload does not match"),
            "{call}: {error:?}"
        );
    }
}

#[test]
fn native_fragment_slot_keeps_default_properties_and_extracts_static_assets() {
    let source = r#"
@fret(1)
template Wrapper {
    box {
        slot trigger {
            button { label: "Fallback"; height: 32px; }
        }
    }
}
template Main {
    box {
        font: "ui.ttf"
        image: "mark.png"
        sprite { texture: "panel.png" }
        custom { @material("hud_glow.wgsl") }
        Wrapper {
            slot trigger {
                button { label: "Custom" }
            }
        }
    }
}
"#;
    let blueprint = parse_native_blueprint(source).expect("native parse");
    let manifest = blueprint.extract_manifest().expect("manifest");
    let assets: Vec<_> = manifest
        .assets
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(assets, ["ui.ttf", "mark.png", "panel.png", "hud_glow.wgsl"]);

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).expect("mount");
    assert_eq!(tree.children(mounted.root()).len(), 1);
}
