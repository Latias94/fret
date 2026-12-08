use fret_core::UiTree;
use fret_data::blueprint::{BlueprintManifest, parse_blueprint, parse_blueprint_with_file_id};
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, MountId, SandboxPolicy, ValidationKind,
};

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
fn pure_calls_trace_strings_only_from_returned_lexical_slots() {
    let source = r#"@fret(1)
extern enabled: Bool
fn choose(_: String) -> String = "host.save"
fn select(flag: Bool, selected: String, unused: String) -> String {
    let _ignored = unused
    let result = selected
    match (flag, result) { (true, name) => name, (false, _) => "host.fallback" }
}
template Main {
    button {
        on click => {
            emit (choose("caption"))()
            emit (select(enabled, "host.select", "tooltip"))()
        }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    let expected = ["host.fallback", "host.save", "host.select"];
    assert_eq!(action_names(&module.manifest("Main").unwrap()), expected);
    assert_eq!(action_names(&document), expected);
}

#[test]
fn traces_arguments_and_default_results_in_hidden_branches() {
    let source = r#"
@fret(1)

action declared() = "Declared"
template Leaf {
    param on_open: Action<Value>?
    button {
        on click => emit (on_open)()
    }
}
template Form {
    param seed: Action<Value>? = null
    param on_save: Action<Value> = seed ?? "ui.fallback"
    param label: String = "data.default"
    Leaf(on_open: on_save)
    button {
        value: "Edit"
        on click => {
            emit (host.mode == "data.condition" ? on_save : (host.action ?? "ui.alternate"))("data.payload")
        }
    }
    text {
        value: label
    }
}
template Main {
    if (false) {
        Form(seed: "ui.seed")
        Form(seed: "data.overridden", on_save: "ui.supplied", label: "data.argument")
    }
}
template Other {
    Form(on_save: "ui.other")
}
    "#;
    let blueprint = parse_blueprint_with_file_id(source, 27).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    let manifest = module.manifest("Main").unwrap();
    assert_eq!(
        action_names(&manifest),
        [
            "Declared",
            "ui.alternate",
            "ui.fallback",
            "ui.seed",
            "ui.supplied"
        ]
    );
    assert_eq!(
        action_names(&document),
        [
            "Declared",
            "ui.alternate",
            "ui.fallback",
            "ui.other",
            "ui.seed",
            "ui.supplied"
        ]
    );
    for entry in &manifest.actions {
        assert_eq!(entry.span.file_id, 27);
        let lexeme = &source[entry.span.start..entry.span.start + entry.span.len];
        assert!(
            lexeme.contains(entry.name.as_str()),
            "{entry:?} at {lexeme}"
        );
    }
    assert_eq!(
        action_names(&module.manifest("Other").unwrap()),
        ["Declared", "ui.alternate", "ui.other"]
    );
}

#[test]
fn a_template_selected_as_the_entry_resolves_its_defaults_without_call_arguments() {
    let source = r#"
        @fret(1)

        template Panel {
            param seed: Action<Value> = "ui.seed"
            param on_save: Action<Value> = seed ?? "ui.fallback"
            button {
                on click => emit (on_save)()
            }
        }
        template Main {
            Panel(seed: "ui.caller")
        }
    "#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    assert_eq!(
        action_names(&module.manifest("Panel").unwrap()),
        ["ui.fallback", "ui.seed"]
    );
    assert_eq!(
        action_names(&module.manifest("Main").unwrap()),
        ["ui.caller", "ui.fallback"]
    );
}

#[test]
fn whole_document_actions_include_main_at_the_root_and_as_a_callee() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            param on_save: Action<Value> = "ui.entry"
            button {
                on click => emit (on_save)()
            }
        }
        template Caller {
            Main(on_save: "ui.caller")
        }
        "#,
    )
    .unwrap();
    assert_eq!(
        action_names(&source.extract_manifest().unwrap()),
        ["ui.caller", "ui.entry"]
    );
    assert_eq!(
        action_names(&source.compile(&[]).unwrap().manifest("Main").unwrap()),
        ["ui.entry"]
    );
}

#[test]
fn slot_exports_use_the_projecting_call_and_slot_content_keeps_caller_values() {
    let source = r#"
@fret(1)

template Leaf {
    param on_open: Action<Value>?
    button {
        on click => emit (on_open)()
    }
}
template Shell {
    param on_open: Action<Value>? = null
    slot footer(handler: on_open)
    slot default(handler: "ui.default_slot")
    slot fallback(handler: "ui.slot_fallback") {
        button {
            on click => emit (handler)()
        }
    }
}
template Wrapper {
    param on_open: Action<Value>? = null
    param handler: Action<Value> = "data.shadowed"
    Shell(on_open: "ui.projected") {
        slot footer(handler: projected) {
            Leaf(on_open: projected)
            button {
                on click => emit (on_open)()
            }
        }
        button {
            on click => emit (handler)()
        }
    }
    Shell(on_open: "data.other_call") {
        slot footer {
            text {
                value: handler
            }
        }
    }
}
template Main {
    Wrapper(on_open: "ui.caller")
}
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
    assert_eq!(
        &source[projected.span.start..projected.span.start + projected.span.len],
        r#""ui.projected""#
    );
}

#[test]
fn nested_slots_and_typed_action_arguments_trace_to_action_sinks() {
    let source = r#"
        @fret(1)

        template Projector {
            slot inner(callback: "ui.projected")
        }
        template Wrapper {
            Projector() {
                slot inner {
                    slot outer(handler: callback)
                }
            }
        }
        template Forward {
            param callback: Action<Value>
            button { on click => emit (callback)() }
        }
        template Data {
            param on_click: Action<Value>
            text {
                value: "Label"
            }
        }
        template Main {
            Wrapper() {
                slot outer {
                    Forward(callback: handler)
                }
            }
            Data(on_click: "data.unused")
        }
    "#;
    let blueprint = parse_blueprint(source).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    let module = blueprint.compile(&[]).unwrap();
    for manifest in [document, module.manifest("Main").unwrap()] {
        assert_eq!(action_names(&manifest), ["ui.projected"]);
        assert!(manifest.read_paths.is_empty(), "{:?}", manifest.read_paths);
    }
}

#[test]
fn hidden_static_action_requires_a_grant_and_dynamic_source_remains_a_read() {
    let source = r#"
@fret(1)

extern host_action: String? = "host.action"
template Form {
    param on_save: String? = null
    button {
        on click => {
            emit (host_action ?? on_save)()
        }
    }
}
template Main {
    if (false) {
        Form(on_save: "save")
    }
}
    "#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("host.action");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let errors = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::Action, "{errors:?}");
    let span = errors[0].span;
    assert_eq!(&source[span.start..span.start + span.len], r#""save""#);
    assert!(tree.is_empty());

    policy.allow_action("mod.editor.save", ActionPermission::default());
    draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
}
#[test]
fn compiled_document_includes_default_invocations_and_globals() {
    let source = r#"
        @fret(1)

        action other_open() = "other.open"
        extern host_caption: String = "host.caption"
        template Control {
            param action_name: Action<Value> = "control.default"
            button {
                value: host_caption
                on click => emit (action_name)()
            }
        }
        template Main {
            Control(action_name: "control.override")
        }
        template Other {
            button {
                value: "Auxiliary"
                on click => emit other_open()
            }
        }
    "#;
    let module = fret_data::parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    assert_eq!(
        action_names(&module.manifest("Main").unwrap()),
        ["control.override", "other.open"]
    );
    let document = module.manifest_all().unwrap();
    assert_eq!(
        action_names(&document),
        [
            "control.default",
            "control.override",
            "other.open",
            "other.open",
        ]
    );
    assert!(
        document
            .read_paths
            .iter()
            .any(|path| path.name == "host.caption")
    );
}
