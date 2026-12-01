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
fn traces_arguments_and_default_results_in_hidden_branches() {
    let source = r#"
        action Declared
        template Leaf { button on-click="{on_open}"; }
        template Form {
            param seed: action = #null
            param on_save: action = "{seed ?? 'ui.fallback'}"
            param label: string = "data.default"
            use Leaf on_open="{on_save}"
            button "Edit" {
                on "click" {
                    emit "{host.mode == 'data.condition' ? on_save : (host.action ?? 'ui.alternate')}" arg="data.payload"
                }
            }
            text "{label}"
        }
        template Main {
            if "false" {
                use Form seed="ui.seed"
                use Form seed="data.overridden" on_save="ui.supplied" label="data.argument"
            }
        }
        template Other { use Form on_save="ui.other"; }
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
        template Panel {
            param seed: action = "ui.seed"
            param on_save: action = "{seed ?? 'ui.fallback'}"
            button on-click="{on_save}"
        }
        template Main { use Panel seed="ui.caller"; }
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
        template Main {
            param on_save: action = "ui.entry"
            button on-click="{on_save}"
        }
        template Caller { use Main on_save="ui.caller"; }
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
        template Leaf { button on-click="{on_open}"; }
        template Shell {
            param on_open: action = #null
            slot footer handler="{on_open}"
            slot default handler="ui.default_slot"
            slot fallback handler="ui.slot_fallback" { button on-click="{handler}"; }
        }
        template Wrapper {
            param on_open: action = #null
            param handler: action = "data.shadowed"
            use Shell on_open="ui.projected" {
                slot footer {
                    use Leaf on_open="{handler}"
                    button on-click="{on_open}"
                }
                button on-click="{handler}"
            }
            use Shell on_open="data.other_call" { slot footer { text "{handler}"; }; }
        }
        template Main { use Wrapper on_open="ui.caller"; }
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
        r#"on_open="ui.projected""#
    );
}

#[test]
fn nested_slots_and_forwarded_event_properties_trace_to_action_sinks() {
    let source = r#"
        template Projector { slot inner callback="ui.projected"; }
        template Wrapper {
            use Projector { slot inner { slot outer handler="{callback}"; }; }
        }
        template Forward { button ...rest; }
        template Data { text "Label"; }
        template Main {
            use Wrapper {
                slot outer { use Forward on-click="{handler}"; }
            }
            use Data on-click="data.unused"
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
        template Form {
            param on_save: action = #null
            button { on "click" { emit "{host.action ?? on_save}"; }; }
        }
        template Main { if "false" { use Form on_save="save"; }; }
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
    assert_eq!(errors[0].kind, ValidationKind::Action);
    let span = errors[0].span;
    assert_eq!(
        &source[span.start..span.start + span.len],
        r#"on_save="save""#
    );
    assert!(tree.is_empty());

    policy.allow_action("mod.editor.save", ActionPermission::default());
    draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
}
#[test]
fn compiled_document_includes_default_invocations_and_globals() {
    let source = r#"
        extern "host.caption" string
        template Control {
            param action_name: action = "control.default"
            button "{host.caption}" on-click="{action_name}"
        }
        template Main { use Control action_name="control.override"; }
        template Other { button "Auxiliary" on-click="other.open"; }
    "#;
    let module = fret_data::parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap();
    assert_eq!(
        action_names(&module.manifest("Main").unwrap()),
        ["control.override"]
    );
    let document = module.manifest_all().unwrap();
    assert_eq!(
        action_names(&document),
        ["control.default", "control.override", "other.open"]
    );
    assert!(
        document
            .read_paths
            .iter()
            .any(|path| path.name == "host.caption")
    );
}
