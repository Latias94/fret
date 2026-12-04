use fret_core::{ChangeSource, ContextLookup, EventKind, SeatId, UiTree};
use fret_data::patch::{CustomTagSpec, mount_blueprint, patch_blueprint};
use fret_data::schema::{PartPlacement, PartSpec, PropSpec, PropType, TagDescriptor};
use fret_data::{DataStore, UiValue, parse_native_blueprint};

#[test]
fn pack_key_survives_a_wrapper_parameter_of_the_same_name() {
    let source = r#"@fret(1)
template Leaf {
    param ...rest: Props
    box &face { ...rest; }
}
template Wrapper {
    param opacity: Number = 0.25
    param ...rest: Props
    Leaf ...rest
}
template Main { Wrapper(opacity: 0.125) ...{ opacity: 0.75; } }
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
fn packs_reject_missing_and_duplicate_receivers_and_duplicate_bindings() {
    for (body, issue) in [
        ("box { ...rest; ...rest; }", "exactly one receiver"),
        (
            "if (flag) { box { ...rest; } } else { box; }",
            "exactly one receiver",
        ),
        (
            "if (flag) { box { ...rest; } box { ...rest; } } else { box { ...rest; } }",
            "exactly one receiver",
        ),
        (
            "match (flag) { true => { box { ...rest; } }; false => { box; } }",
            "exactly one receiver",
        ),
    ] {
        let source = format!(
            "@fret(1)\nextern flag: Bool\ntemplate Main {{\nparam ...rest: Props\n{body}\n}}"
        );
        let error = parse_native_blueprint(&source)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(issue), "{error:?}");
    }
    let source = r#"@fret(1)
template Leaf { param ...rest: Props; box { ...rest; } }
template Main { Leaf ...{ opacity: 0.25; opacity: 0.75; } }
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
        text &supply { value: f"{has_slot(\"body\")}"; }
        text &output { value: f"{slot_has_output(\"body\")}"; }
        text &other { value: f"{slot_has_output(\"other\")}"; }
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
fn merge_checks_roots_through_template_branches() {
    for invalid in ["", "box; box;"] {
        let source = format!(
            r#"@fret(1)
extern flag: Bool
template Projected {{ if (flag) {{ box; }} else {{ {invalid} }} }}
template Receiver {{ slot body(merge: true); }}
template Main {{ Receiver {{ slot body {{ Projected; }} }} }}
"#
        );
        let error = parse_native_blueprint(&source)
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(
            error.message.contains("exactly one native root"),
            "{error:?}"
        );
    }
}

#[test]
fn merge_rejects_structural_part_and_observer_writer_conflicts_before_mount() {
    for (projection, root, diagnostic) in [
        (
            "slot body(merge: true, part: trigger);",
            "button @part(content);",
            "conflicting structural part",
        ),
        (
            "slot body(merge: true) { on click => set count = 1; }",
            "button { on click => set count = 2; }",
            "duplicate event writer",
        ),
    ] {
        let source = format!(
            r#"@fret(1)
state count: Int = 0
template Receiver {{ {projection} }}
template Button {{ {root} }}
template Main {{ Receiver {{ slot body {{ Button; }} }} }}
"#
        );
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
        trigger-wrapper: true;
        slot trigger(anchor: true, part: trigger, handle: &anchor)
    }
}
template Main { Receiver { slot trigger { button &face { on click => emit activate(); } } } }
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
    let anchor = tree.find_by_key(owner, "anchor").unwrap();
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
    let anchor = tree.find_by_key(mounted.root(), "anchor").unwrap();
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
template Leaf {{ box &owner {{ slot body(message: "exported") @branch("projection") {{ text &fallback {{ value: "fallback"; }} }} }} }}
template Wrapper {{
    text &output {{ value: f"{{slot_has_output("body")}}"; }}
    Leaf {{ slot body(relay: true) @branch("{label}") }}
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
    let supplied =
        r#"slot body(message: renamed) { text &content { value: f"{lexical} {renamed}"; } }"#;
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
fn props_checks_narrowed_terminal_grants_and_event_writers_across_wrappers() {
    let source = r#"@fret(1)
state opacity: Number = 0.75
action finish()
template Leaf { param ...rest: Props; pack_sink &face { ...rest; } }
template Wrapper { param ...rest: Props; Leaf ...rest }
template Main { Wrapper ...{ opacity: 0.75; } }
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

    let events = source
        .replace(
            "pack_sink &face { ...rest; }",
            "box { button &face { ...rest; } }",
        )
        .replace("opacity: 0.75; }", "on click => emit finish(); }");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(&events).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let face = tree.find_by_key(mounted.root(), "face").unwrap();
    assert!(tree.trigger(face, &EventKind::Click, ChangeSource::Programmatic));
    assert_eq!(store.drain_actions(&mut tree).len(), 1);
    let duplicate = events.replace(
        "button &face { ...rest; }",
        "button &face { ...rest; on click => emit finish(); }",
    );
    let error = parse_native_blueprint(&duplicate)
        .and_then(|source| source.compile(&[]))
        .unwrap_err();
    assert!(error.message.contains("duplicate event writer"), "{error}");
}

#[test]
fn component_call_context_reconciles_null_mask_and_missing_on_the_same_owner() {
    let source = |context| {
        format!(
            r#"@fret(1)
state value: String? = null
template Last {{ box &owner {{ button &child; }} }}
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
        let invalid = source("command-context { entity: value; }")
            .replace("box &owner { button &child; }", body);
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
fn props_forward_the_lexical_write_route_and_its_commit_policy_together() {
    let source = r#"@fret(1)
state target: String = "caller"
template Leaf { param ...rest: Props; text_input &editor { value: "default"; ...rest; } }
template Middle { param ...rest: Props; Leaf ...rest }
template Wrapper {
    state target: String = "shadow"
    param ...rest: Props
    Middle ...rest
}
template Main { Wrapper ...{ value <=> target using enter; } }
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
    param value: String? @inout(required: true)
    text_input &editor @forward(value, value)
}
"#;
    for invalid in [
        template.replace(
            "String? @inout(required: true)",
            "String? = null @inout(required: true)",
        ) + "template Main { Receiver; }",
        template.to_owned() + "template Main { Receiver(value: null); }",
        template.to_owned()
            + "template Wrapper { param input: String? = null; Receiver @forward(value, input); }\ntemplate Main { Wrapper; }",
        template.to_owned()
            + "template Wrapper { param input: String? = null; Receiver @forward(value, input, omitted: \"default\"); }\ntemplate Main { Wrapper; }",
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
        assert!(error.message.contains("route"), "{error}");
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
