use fret_core::{ChangeSource, ContextLookup, EventKind, SeatId, UiTree};
use fret_data::patch::{CustomTagSpec, mount_blueprint, patch_blueprint};
use fret_data::schema::{PartPlacement, PartSpec, PropSpec, PropType, TagDescriptor};
use fret_data::{DataStore, UiValue, parse_native_blueprint};

#[test]
fn root_override_survives_a_wrapper_parameter_of_the_same_name() {
    let source = r#"@fret(1)
template Leaf {
    forward root: Props<Paint>
    box &face ...root { key: "face" }
}
template Wrapper {
    param opacity: Number = 0.25
    forward root: Props<Paint>
    Leaf ...root
}
template Main { Wrapper(opacity: 0.125) { root { opacity: 0.75; } } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let face = tree.find_by_key(mounted.root(), "face").unwrap();
    assert_eq!(
        mounted.active_prop(&store, face, "opacity"),
        Some(0.75.into())
    );
}

#[test]
fn root_grants_reject_missing_and_duplicate_receivers_and_duplicate_bindings() {
    for (body, issue) in [
        ("box ...root; box ...root;", "exactly one receiver"),
        (
            "if (flag) { box ...root; } else { box; }",
            "exactly one receiver",
        ),
        (
            "if (flag) { box ...root; box ...root; } else { box ...root; }",
            "exactly one receiver",
        ),
        (
            "match (flag) { true => { box ...root; }; false => { box; } }",
            "exactly one receiver",
        ),
    ] {
        let source = format!(
            "@fret(1)\nextern flag: Bool\ntemplate Main {{\nforward root: Props<Paint>\n{body}\n}}"
        );
        let error = parse_native_blueprint(&source)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(issue), "{error:?}");
    }
    let source = r#"@fret(1)
template Leaf { forward root: Props<Paint>; box ...root; }
template Main { Leaf { root { opacity: 0.25; opacity: 0.75; } } }
"#;
    let error = parse_native_blueprint(source)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(error.message.contains("duplicate canonical"), "{error:?}");
}

#[test]
fn slot_output_tracks_selected_topology_and_independent_supply() {
    let source = r#"@fret(1)
state shown: Bool = false
template Receiver {
    box {
        text &supply { key: "supply"; value: f"{has_slot(\"body\")}"; }
        text &output { key: "output"; value: f"{slot_has_output(\"body\")}"; }
        text &other { key: "other"; value: f"{slot_has_output(\"other\")}"; }
        slot body { text("fallback"); }
        slot other
    }
}
template Main { Receiver { slot body { if (shown) { text("visible"); } } } }
"#;
    let source = source.replace("\\\"", "\"");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(&source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let label =
        |tree: &UiTree, store: &DataStore, mounted: &fret_data::patch::MountedBlueprint, key| {
            mounted.active_prop(
                store,
                tree.find_by_key(mounted.root(), key).unwrap(),
                "value",
            )
        };
    assert_eq!(
        label(&tree, &store, &mounted, "supply"),
        Some("true".into())
    );
    assert_eq!(
        label(&tree, &store, &mounted, "output"),
        Some("false".into())
    );
    assert_eq!(
        label(&tree, &store, &mounted, "other"),
        Some("false".into())
    );
    let shown = store
        .find_path(&mounted.namespace().qualify("shown"))
        .unwrap();
    assert!(store.set(shown, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        label(&tree, &store, &mounted, "output"),
        Some("true".into())
    );
    let fallback = source.replace(
        "Receiver { slot body { if (shown) { text(\"visible\"); } } }",
        "Receiver;",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_native_blueprint(&fallback).unwrap(),
    )
    .unwrap();
    assert_eq!(
        label(&tree, &store, &mounted, "supply"),
        Some("false".into())
    );
    assert_eq!(
        label(&tree, &store, &mounted, "output"),
        Some("true".into())
    );
}

#[test]
fn slot_output_cannot_control_its_own_projection() {
    let source = r#"@fret(1)
template Main { if (slot_has_output("body")) { slot body { text("cycle"); } } }
"#;
    let error = parse_native_blueprint(source)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(
        error.message.contains("cyclic slot_has_output"),
        "{error:?}"
    );
}

#[test]
fn fragment_slots_project_zero_or_many_roots_from_template_branches() {
    let source = r#"@fret(1)
state flag: Bool = false
template Projected { if (flag) { box; box; } }
template Receiver { slot body; }
template Main { Receiver { slot body { Projected; } } }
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
    assert!(tree.children(mounted.root()).is_empty());
    let flag = store
        .find_path(&mounted.namespace().qualify("flag"))
        .unwrap();
    assert!(store.set(flag, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mounted.root()).len(), 2);
}

#[test]
fn retired_merge_options_and_duplicate_event_writers_fail_before_mount() {
    for (body, diagnostic) in [
        ("slot content(merge: true, part: trigger);", "anchor: true"),
        (
            "button { on click => set count = 1; on click => set count = 2; }",
            "duplicate event writer",
        ),
    ] {
        let source = format!("@fret(1)\nstate count: Int = 0\ntemplate Main {{ {body} }}");
        let error = parse_native_blueprint(&source)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
}

const ANCHOR_OWNER: CustomTagSpec = CustomTagSpec::new("anchor_owner", &[])
    .with_parts(&[PartSpec::required("trigger").with_placement(PartPlacement::DirectChild)])
    .with_properties(&[PropSpec::new("trigger-wrapper", PropType::Bool)]);

#[test]
fn anchor_requires_an_admitted_trigger_wrapper_and_keeps_the_callers_handler() {
    let source = r#"@fret(1)
action activate()
template Receiver {
    anchor_owner &owner {
        key: "owner"
        trigger-wrapper: true;
        slot trigger(anchor: true, part: trigger, handle: anchor)
    }
}
template Main { Receiver { slot trigger { button &face { key: "face"; on click => emit activate(); } } } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&[ANCHOR_OWNER])
        .unwrap();
    let mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let owner = tree.find_by_key(mounted.root(), "owner").unwrap();
    let anchor = tree.children(owner)[0];
    assert_eq!(tree.key(anchor), None);
    let face = tree.find_by_key(anchor, "face").unwrap();
    assert_eq!(tree.children(owner), &[anchor]);
    assert_eq!(tree.children(anchor), &[face]);
    assert_eq!(mounted.part(anchor), Some("trigger"));
    assert!(!tree.trigger(anchor, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(face, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        matches!(store.drain_actions(&mut tree).as_slice(), [fret_data::UiAction::Trigger { action, .. }] if store.action_interner().resolve(*action) == Some("activate"))
    );
    let denied = source.replace("trigger-wrapper: true", "trigger-wrapper: false");
    let error = parse_native_blueprint(&denied)
        .unwrap()
        .compile(&[ANCHOR_OWNER])
        .unwrap_err();
    assert!(
        error
            .message
            .contains("descriptor-approved trigger-wrapper"),
        "{error}"
    );
    let guarded = source
        .replace(
            "action activate()",
            "state wrap: Bool = true\naction activate()",
        )
        .replace("trigger-wrapper: true", "trigger-wrapper: wrap");
    let program = parse_native_blueprint(&guarded)
        .unwrap()
        .compile(&[ANCHOR_OWNER])
        .unwrap();
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let owner = tree.find_by_key(mounted.root(), "owner").unwrap();
    let anchor = tree.children(owner)[0];
    let wrap = store
        .find_path(&mounted.namespace().qualify("wrap"))
        .unwrap();
    assert!(store.set(wrap, false.into()));
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(
        error
            .message
            .contains("does not enable its trigger wrapper"),
        "{error}"
    );
    assert!(mounted.is_live_node(anchor));
}

#[test]
fn relay_keeps_supply_scope_and_its_labeled_retained_hop() {
    let source = |label, supplied| {
        format!(
            r#"@fret(1)
template Leaf {{ box &owner {{ key: "owner"; slot body(message: "exported") @key("projection") {{ text &fallback {{ key: "fallback"; value: "fallback"; }} }} }} }}
template Wrapper {{
    text &output {{ key: "output"; value: f"{{slot_has_output("body")}}"; }}
    Leaf {{ slot body(relay: true) @key("{label}") }}
}}
template Main {{
    state lexical: String = "caller"
    Wrapper {{ {supplied} }}
}}
"#
        )
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let supplied = r#"slot body(message: renamed) { text &content { key: "content"; value: f"{lexical} {renamed}"; } }"#;
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(&source("relay", supplied)).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let owner = tree.find_by_key(mounted.root(), "owner").unwrap();
    let content = tree.find_by_key(owner, "content").unwrap();
    assert_eq!(tree.children(owner), &[content]);
    assert_eq!(
        mounted.active_prop(&store, content, "value"),
        Some("caller exported".into())
    );
    let output = tree.find_by_key(mounted.root(), "output").unwrap();
    assert_eq!(
        mounted.active_prop(&store, output, "value"),
        Some("true".into())
    );
    for (label, supply) in [
        ("relay", supplied),
        ("different", supplied),
        ("different", "slot body {}"),
        ("different", ""),
    ] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_native_blueprint(&source(label, supply)).unwrap(),
        )
        .unwrap();
        assert_eq!(tree.find_by_key(mounted.root(), "owner"), Some(owner));
        assert_eq!(
            mounted.active_prop(&store, output, "value"),
            Some(
                if supply == "slot body {}" {
                    "false"
                } else {
                    "true"
                }
                .into()
            )
        );
        match supply {
            "" => assert!(tree.find_by_key(owner, "fallback").is_some()),
            "slot body {}" => assert!(tree.children(owner).is_empty()),
            _ => assert_eq!(
                tree.find_by_key(owner, "content") == Some(content),
                label == "relay"
            ),
        }
    }
}

const PACK_SINK: CustomTagSpec = CustomTagSpec::new("pack_sink", &[])
    .with_properties(&[PropSpec::new("opacity", PropType::Scalar)]);

fn narrow_props() -> TagDescriptor {
    let mut descriptor = PACK_SINK.descriptor("audit", 1, "audit.pack");
    let property = descriptor
        .properties
        .iter_mut()
        .find(|property| property.key == "opacity")
        .unwrap();
    property.forward = true;
    property.modes.remove(&fret_data::schema::BindingMode::Read);
    descriptor
}

#[test]
fn root_grants_check_narrowed_terminal_properties_across_wrappers() {
    let source = r#"@fret(1)
state opacity: Number = 0.75
template Leaf { forward root: Props<Paint>; pack_sink &face ...root; }
template Wrapper { forward root: Props<Paint>; Leaf ...root }
template Main { Wrapper { root { opacity: 0.75; } } }
"#;
    let tags = [PACK_SINK.with_authoring_descriptor(narrow_props)];
    let compile = |source| parse_native_blueprint(source).and_then(|source| source.compile(&tags));
    compile(source).unwrap();
    let read = source.replace("opacity: 0.75; }", "opacity: opacity; }");
    let error = compile(&read).unwrap_err();
    assert!(
        error
            .message
            .contains("outside the receiver's Props grants"),
        "{error}"
    );

    let layout = source.replace("opacity: 0.75;", "width: 50px;");
    let error = compile(&layout).unwrap_err();
    assert!(error.message.contains("Props grants"), "{error}");

    let event = source.replace("opacity: 0.75;", "on-click: \"finish\";");
    let error = parse_native_blueprint(&event).unwrap_err();
    assert!(error.message.contains("use an on handler"), "{error}");
}

#[test]
fn component_call_context_reconciles_null_mask_and_missing_on_the_same_owner() {
    let source = |context| {
        format!(
            r#"@fret(1)
state value: String? = null
template Last {{ box &owner {{ key: "owner"; button &child {{ key: "child" }} }} }}
template Wrapper {{ Last; }}
template Main {{ Wrapper {{ {context} }} }}
"#
        )
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(&source("command-context { entity: value; }")).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let child = tree.find_by_key(mounted.root(), "child").unwrap();
    let owner = tree.find_by_key(mounted.root(), "owner").unwrap();
    for (authored, expected) in [
        (
            "command-context { entity: value; }",
            ContextLookup::Found(&UiValue::Null),
        ),
        ("command-context { mask entity; }", ContextLookup::Masked),
        ("", ContextLookup::Missing),
    ] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_native_blueprint(&source(authored)).unwrap(),
        )
        .unwrap();
        assert_eq!(tree.find_by_key(mounted.root(), "owner"), Some(owner));
        assert_eq!(tree.find_by_key(mounted.root(), "child"), Some(child));
        let context = tree
            .capture_command_context(mounted.root(), SeatId::PRIMARY, Some(child))
            .unwrap();
        assert_eq!(context.slot("entity"), expected);
    }
    for body in ["", "box; box;"] {
        let invalid = source("command-context { entity: value; }").replace(
            r#"box &owner { key: "owner"; button &child { key: "child" } }"#,
            body,
        );
        let error = parse_native_blueprint(&invalid)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(
            error.message.contains("exactly one native root"),
            "{error:?}"
        );
    }
}

#[test]
fn inout_parameters_forward_the_lexical_write_route_and_commit_policy() {
    let source = r#"@fret(1)
state target: String = "caller"
template Leaf { param inout! value: String; text_input &editor { key: "editor"; value <=> value; } }
template Middle { param inout! value: String; Leaf(value <=> value); }
template Wrapper {
    state target: String = "shadow"
    param inout! value: String
    Middle(value <=> value)
}
template Main { Wrapper(value <=> target using enter); }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let editor = tree.find_by_key(mounted.root(), "editor").unwrap();
    let route = mounted.write_binding(editor, "value").unwrap();
    assert_eq!(route.commit, fret_core::CommitPolicy::Enter);
    assert_eq!(
        store.resolve_path(route.path),
        Some(mounted.namespace().qualify("target").as_str())
    );
    assert_eq!(
        mounted.active_prop(&store, editor, "value"),
        Some("caller".into())
    );
}

#[test]
fn required_inout_needs_a_route_after_supply_resolution() {
    let template = r#"@fret(1)
state target: String? = null
template Receiver {
    param inout! value: String?
    text_input &editor { key: "editor"; value <=> value; }
}
"#;
    for (invalid, issue) in [
        (
            template.replace(
                "param inout! value: String?",
                "param inout! value: String? = null",
            ) + "template Main { Receiver; }",
            "default",
        ),
        (
            template.to_owned() + "template Main { Receiver(value: null); }",
            "route",
        ),
        (
            template.to_owned()
                + "template Wrapper { param inout input: String? = null; Receiver(value <=>? input); }\ntemplate Main { Wrapper; }",
            "route",
        ),
        (
            template.to_owned()
                + "template Wrapper { param inout input: String? = null; Receiver(value <=>? (input ?? null)); }\ntemplate Main { Wrapper; }",
            "route",
        ),
    ] {
        let result = parse_native_blueprint(&invalid).and_then(|source| {
            mount_blueprint(
                &mut UiTree::new(),
                &mut DataStore::new(),
                source,
                "Main",
                None,
            )
        });
        let error = result.unwrap_err();
        assert!(error.message.contains(issue), "{error}");
    }
    let valid = template.to_owned() + "template Main { Receiver(value <=> target); }";
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(&valid).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let editor = tree.find_by_key(mounted.root(), "editor").unwrap();
    let route = mounted.write_binding(editor, "value").unwrap();
    assert_eq!(
        store.resolve_path(route.path),
        Some(mounted.namespace().qualify("target").as_str())
    );
    assert_eq!(store.get(route.path), Some(&UiValue::Null));
}
