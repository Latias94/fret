use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, UiAction, UiTree, ValueEdit,
    layout::{Length, SafeEdge},
};
use fret_data::blueprint::{PropExpr, SourceSpan, parse_blueprint, parse_blueprint_with_file_id};
use fret_data::{BlueprintNode, DataStore, UiBlueprint, UiValue, patch::mount_blueprint};
use fret_render::Color;

fn declaration<'a>(ui: &'a UiBlueprint, tag: &str) -> &'a BlueprintNode {
    ui.declarations(tag).next().unwrap()
}

#[test]
fn parses_hud_and_editor_fret_kdl_blueprints() {
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    // Showcase assets are distributed with the repository checkout.
    if !examples.is_dir() {
        return;
    }
    let parse =
        |name| parse_blueprint(&std::fs::read_to_string(examples.join(name)).unwrap()).unwrap();
    let hud = parse("hud.fret");
    let editor = parse("editor.fret");
    assert!(hud.declarations("style").next().is_some());
    let template = hud
        .declarations("template")
        .find(|node| node.arg(0).and_then(|entry| entry.as_str()) == Some("PlayerHud"))
        .unwrap();
    let editor = declaration(&editor, "template");
    assert_eq!(editor.arg(0).unwrap().as_str(), Some("EditorWorkspace"));
    assert!(!template.children.is_empty());
    let manifest = hud.extract_manifest().unwrap();
    assert!(!manifest.actions.is_empty());
    assert!(!manifest.read_paths.is_empty());
}

#[test]
fn retains_entry_order_annotations_and_spans() {
    let source = r##"// café
style "#main" {
transition bg duration=(ms)180 (meta)ease-out duration="0.2s"
width (pct)50 "100vw" "safe-top+12" $ui::width "#18181bcc"
}
"##;
    let ui = parse_blueprint_with_file_id(source, 27).unwrap();
    let style = declaration(&ui, "style");
    assert_eq!(style.span.start, source.find("style").unwrap());
    assert_eq!(style.arg(0).unwrap().as_str(), Some("#main"));
    let transition = &style.children[0];
    let entries = [
        ("bg", None, None),
        ("duration=(ms)180", Some("duration"), Some("ms")),
        ("(meta)ease-out", None, Some("meta")),
        ("duration=\"0.2s\"", Some("duration"), None),
    ];
    assert_eq!(transition.entries.len(), entries.len());
    let mut position = transition.span.start;
    for (entry, (lexeme, name, annotation)) in transition.entries.iter().zip(entries) {
        let start = position + source[position..].find(lexeme).unwrap();
        assert_eq!(
            entry.span,
            SourceSpan {
                file_id: 27,
                start,
                len: lexeme.len()
            }
        );
        assert_eq!(entry.name.as_deref(), name);
        assert_eq!(entry.annotation.as_deref(), annotation);
        position = start + lexeme.len();
    }
    assert_eq!(transition.arg(1).unwrap().as_str(), Some("ease-out"));
    let duration = &transition.prop("duration").unwrap().value;
    assert_eq!(*duration, PropExpr::Literal(UiValue::F64(200.0)));
    let token = &style.children[1].entries[3].value;
    assert_eq!(*token, PropExpr::Token("$ui::width".into()));
    for value in [r##""#wrong""##, "180ms"] {
        let source = format!("style card {{ bg {value}; }}");
        let error = parse_blueprint_with_file_id(&source, 9).unwrap_err();
        assert_eq!(error.span.file_id, 9);
        assert!(error.span.start > 0 && error.span.len > 0);
    }
}

#[test]
fn manifest_collects_external_paths_and_reference_sites() {
    let source = r#"
computed total "hp + bonus"
template Card { text "{title}" caption=(t)"hud.title"; }
template Hud {
for item=row in="{rows}" key=id { use Card title="{row.name} ({hp})"; }
input bind:value="{name}" on-edit=rename texture="100vw"
sprite texture="asset://sprites/hero.png"
}
"#;
    let ui = parse_blueprint(source).unwrap();
    let manifest = ui.extract_manifest().unwrap();
    let reads = &manifest.read_paths;
    let paths: Vec<_> = reads.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(paths, ["hp", "bonus", "$locale.rev", "rows", "hp", "name"]);
    let write = &manifest.write_paths[1];
    let span = write.span;
    assert_eq!(write.name, "name");
    let text = source[span.start..span.start + span.len].trim();
    assert_eq!(text, r#"bind:value="{name}""#);
    assert_eq!(manifest.actions[0].name, "rename");
    assert_eq!(manifest.assets.len(), 1);
    assert_eq!(manifest.assets[0].name, "asset://sprites/hero.png");
}

#[test]
fn coerces_units_and_colors_in_value_contexts_only() {
    let ui = parse_blueprint(
        r##"
style card { background "#ff0000"; locale "es"; }
tokens { spanish "es"; suffix "ems"; dash "-s"; dot ".%"; }
state delay (s)10
template Main {
    text "#1" value="50%" text="10s" font-family="100vw" locale="es"
    button "safe-start" label="#ff0000"
    text_input "180ms" haptic="1s"
    box placeholder="#1" width="50%" padding-start="safe-start+12" padding-end="safe-end-2"
}
"##,
    )
    .unwrap();
    let [text, button, input, container] = declaration(&ui, "template").children.as_slice() else {
        panic!("expected four roots")
    };
    for (node, arg, props) in [
        (
            text,
            "#1",
            &[
                ("value", "50%"),
                ("text", "10s"),
                ("font-family", "100vw"),
                ("locale", "es"),
            ][..],
        ),
        (button, "safe-start", &[("label", "#ff0000")]),
        (input, "180ms", &[("haptic", "1s")]),
    ] {
        assert_eq!(node.arg(0).unwrap().as_str(), Some(arg));
        for &(name, expected) in props {
            assert_eq!(node.prop(name).unwrap().as_str(), Some(expected));
        }
    }
    assert_eq!(container.prop("placeholder").unwrap().as_str(), Some("#1"));
    for (name, length) in [
        ("width", Length::Percent(50.0)),
        (
            "padding-start",
            Length::SafeInset(SafeEdge::InlineStart, 12.0),
        ),
        ("padding-end", Length::SafeInset(SafeEdge::InlineEnd, -2.0)),
    ] {
        assert_eq!(
            container.prop(name).unwrap().value,
            PropExpr::Literal(UiValue::Length(length))
        );
    }
    let [background, locale] = declaration(&ui, "style").children.as_slice() else {
        panic!("expected background and locale")
    };
    assert!(matches!(
        background.arg(0).unwrap().value,
        PropExpr::Literal(UiValue::Color(_))
    ));
    assert_eq!(locale.arg(0).unwrap().as_str(), Some("es"));
    for (token, value) in declaration(&ui, "tokens")
        .children
        .iter()
        .zip(["es", "ems", "-s", ".%"])
    {
        assert_eq!(token.arg(0).unwrap().as_str(), Some(value));
    }
    assert_eq!(
        declaration(&ui, "state").arg(1).unwrap().value,
        PropExpr::Literal(UiValue::F64(10_000.0))
    );
}

#[test]
fn parses_explicit_colors_without_coercing_custom_edge_prefixes() {
    let source = r##"
        style meter { padding-label "50%"; }
        template Main {
            meter fill=(color)"#80402080" padding-mode="safe-start" margin-note="#waiting" inset-note="1s"
        }
    "##;
    let ui = parse_blueprint(source).unwrap();
    let fill = declaration(&ui, "template").children[0]
        .prop("fill")
        .unwrap();
    assert_eq!(fill.annotation.as_deref(), Some("color"));
    assert_eq!(
        fill.value,
        PropExpr::Literal(UiValue::Color(Color::from_srgb8(128, 64, 32, 128)))
    );
    let style = &declaration(&ui, "style").children[0];
    assert_eq!(style.arg(0).unwrap().as_str(), Some("50%"));
    let node = &declaration(&ui, "template").children[0];
    for (prop, value) in [
        ("padding-mode", "safe-start"),
        ("margin-note", "#waiting"),
        ("inset-note", "1s"),
    ] {
        assert_eq!(node.prop(prop).unwrap().as_str(), Some(value));
    }

    let invalid = r##"template Main { meter fill=(color)"#1234"; }"##;
    let error = parse_blueprint_with_file_id(invalid, 28).unwrap_err();
    assert_eq!(error.span.file_id, 28);
    let range = error.span.start..error.span.start + error.span.len;
    assert_eq!(invalid[range].trim(), r##"fill=(color)"#1234""##);
    assert!(error.message.contains("quoted hex color"));
}

#[test]
fn manifest_compiles_structural_entries_and_templates_in_their_own_modes() {
    let ui = parse_blueprint(
        r#"
computed greeting "'Keep {verbatim}'"
template Main {
    if "visible" {
        for item=row in="rows" key=id {
            text value="'{row.name}' {host.name} "
        }
        text_input bind:value=" {host.edit} "
    }
}
"#,
    )
    .unwrap();
    let condition = &declaration(&ui, "template").children[0];
    let rows = &condition.children[0];
    let edit = &condition.children[1];
    for (entry, code) in [
        (declaration(&ui, "computed").arg(1), "'Keep {verbatim}'"),
        (condition.arg(0), "visible"),
        (rows.prop("in"), "rows"),
        (edit.prop("bind:value"), " {host.edit} "),
    ] {
        assert_eq!(entry.unwrap().value, PropExpr::Expression(code.into()));
    }
    assert_eq!(
        rows.children[0].prop("value").unwrap().value,
        PropExpr::Binding("'{row.name}' {host.name} ".into())
    );
    let manifest = ui.extract_manifest().unwrap();
    let paths: Vec<_> = manifest
        .read_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(paths, ["visible", "rows", "host.name", "host.edit"]);
    assert_eq!(manifest.write_paths[1].name, "host.edit");
}

#[test]
fn manifest_intersects_template_parameters_and_scopes_loop_reads() {
    let ui = parse_blueprint(
        r#"
template Card { text "{title} {optional} {row.name}"; }
template Page {
    use Card title="{host.name}" optional=provided
    for item=row in="rows" key=id { use Card title="{row.name}"; }
    text "{row.name}"
}
"#,
    )
    .unwrap();
    let manifest = ui.extract_manifest().unwrap();
    let reads: Vec<_> = manifest
        .read_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        reads,
        ["optional", "row.name", "host.name", "rows", "row.name"]
    );
}

#[test]
fn manifest_traces_writable_parameters_to_the_calling_path() {
    let source = r#"
extern target string read-only=#true
template Field { text_input bind:value="{target}"; }
template Form { use Field target="{field}"; }
template Main { use Form field="{player.name}"; }
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let manifest = blueprint.extract_manifest().unwrap();
    let [write] = manifest.write_paths.as_slice() else {
        panic!("expected one write: {:?}", manifest.write_paths);
    };
    assert_eq!(write.name, "player.name");
    assert_eq!(
        source[write.span.start..write.span.start + write.span.len].trim(),
        r#"field="{player.name}""#
    );

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let field = tree.children(mount.root())[0];
    assert!(tree.edit_bound_value(
        field,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::Str("updated".into())),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        },
    ));
    let path = store.find_path("player.name").unwrap();
    assert!(matches!(
        store.drain_actions(&mut tree).as_slice(),
        [UiAction::SetPath { path: bound, .. }] if *bound == path
    ));
}

#[test]
fn manifest_does_not_resolve_a_free_write_against_a_caller_loop() {
    let ui = parse_blueprint(
        r#"
        template Field { text_input bind:value="{row.label}"; }
        template Main { for item=row in=items key=id { use Field; }; }
    "#,
    )
    .unwrap();
    let manifest = ui.extract_manifest().unwrap();
    assert_eq!(manifest.write_paths.len(), 1);
    assert_eq!(manifest.write_paths[0].name, "row.label");
}

#[test]
fn compiled_manifest_resolves_incoming_arguments_per_entry() {
    let source = r#"
        template Field {
            text_input bind:value="{target}" on-change=commit
            text "{hint}"
        }
        template Wrapper { use Field target="{value}" hint="{label}"; }
        template Inactive { use Wrapper value="{inactive.value}"; }
        template Main {
            use Wrapper value="{editor.name}" label="{editor.hint}"
            use Wrapper value="{editor.alias}" label=provided
        }
    "#;
    let blueprint = parse_blueprint(source).unwrap();
    let document = blueprint.extract_manifest().unwrap();
    assert!(
        document
            .read_paths
            .iter()
            .any(|path| path.name == "inactive.value")
    );
    let module = blueprint.compile(&[]).unwrap();

    let main = module.manifest("Main").unwrap();
    let read_names: Vec<_> = main
        .read_paths
        .iter()
        .map(|path| path.name.as_str())
        .collect();
    assert_eq!(read_names, ["editor.name", "editor.hint", "editor.alias"]);
    let writes: Vec<_> = main
        .write_paths
        .iter()
        .map(|path| path.name.as_str())
        .collect();
    assert_eq!(writes, ["editor.alias", "editor.name"]);
    for write in &main.write_paths {
        let text = &source[write.span.start..write.span.start + write.span.len];
        assert_eq!(text.trim(), format!("value=\"{{{}}}\"", write.name));
    }
    assert_eq!(main.actions.len(), 1);
    assert_eq!(main.actions[0].name, "commit");
    assert_eq!(
        main.templates
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["Field", "Wrapper", "Main"]
    );

    let inactive = module.manifest("Inactive").unwrap();
    assert_eq!(inactive.write_paths[0].name, "inactive.value");
    assert!(inactive.read_paths.iter().any(|path| path.name == "label"));
    assert!(
        !inactive
            .read_paths
            .iter()
            .any(|path| path.name == "editor.name")
    );
    let field = module.manifest("Field").unwrap();
    assert_eq!(field.write_paths[0].name, "target");
    assert_eq!(module.manifest("Main").unwrap(), main);
    assert!(module.manifest("Missing").is_err());
}

#[test]
fn compiled_manifest_uses_parameter_defaults_only_at_calls_that_need_them() {
    let blueprint = parse_blueprint(
        r#"
        template Field {
            param target "{editor.default_name}"
            text_input bind:value="{target}"
        }
        template Provided { use Field target="{editor.name}"; }
        template Main { use Field; }
        "#,
    )
    .unwrap();
    let module = blueprint.compile(&[]).unwrap();
    for (template, name) in [("Provided", "editor.name"), ("Main", "editor.default_name")] {
        let manifest = module.manifest(template).unwrap();
        let [read] = manifest.read_paths.as_slice() else {
            panic!("unexpected reads: {:?}", manifest.read_paths)
        };
        let [write] = manifest.write_paths.as_slice() else {
            panic!("unexpected writes: {:?}", manifest.write_paths)
        };
        assert_eq!(read.name, name);
        assert_eq!(write, read);
    }
}

#[test]
fn manifest_keeps_both_roles_of_asset_action_entries() {
    use fret_data::asset::AssetRef;
    use std::sync::Arc;

    let mut source = parse_blueprint(
        "template Main { use Button; }\ntemplate Button { button on-click=accept; }",
    )
    .unwrap();
    let button = &mut source.declarations[1].children[0];
    Arc::make_mut(&mut button.entries)[0].value = PropExpr::Asset(AssetRef::new("accept").unwrap());
    let document = source.extract_manifest().unwrap();
    let entry = source.compile(&[]).unwrap().manifest("Main").unwrap();
    assert_eq!(entry.actions, document.actions);
    assert_eq!(entry.assets, document.assets);
    assert_eq!(entry.actions.len(), 1);
    assert_eq!(entry.actions[0].name, "accept");
    assert_eq!(entry.assets, entry.actions);
}

#[test]
fn rejects_valueless_tokens_at_the_token_span() {
    for source in [
        "tokens { accent; }",
        "theme dark { accent; }",
        "theme dark { tokens { accent fallback=#null; } }",
    ] {
        let error = parse_blueprint_with_file_id(source, 8).unwrap_err();
        let span = error.span;
        assert_eq!(span.file_id, 8);
        assert_eq!(span.start, source.find("accent").unwrap());
        assert!(error.message.contains("token value"));
    }
}

#[test]
fn reports_independent_errors_with_locations_and_a_spelling_hint() {
    let source = "// café\ntemplat Main {}\nstate color #nan\nstate missing\n";
    let error = parse_blueprint_with_file_id(source, 7).unwrap_err();
    assert!(error.diagnostics.len() >= 3, "{error}");
    let diagnostic = &error.diagnostics[0];
    assert_eq!(
        (diagnostic.span.file_id, diagnostic.line, diagnostic.column),
        (7, 2, 1)
    );
    assert_eq!(diagnostic.snippet, "templat Main {}");
    assert_eq!(diagnostic.suggestion.as_deref(), Some("template"));
    assert!(error.to_string().contains("templat Main {}\n^"));
}

#[test]
fn state_literals_keep_their_kind_and_deep_documents_are_rejected() {
    let source =
        r##"state channel "#facade"; state progress "50%"; state theme (color)"#facade";"##;
    let document = parse_blueprint(source).unwrap();
    let values: Vec<_> = document
        .declarations("state")
        .map(|state| &state.arg(1).unwrap().value)
        .collect();
    assert_eq!(
        values,
        [
            &PropExpr::Literal(UiValue::Str("#facade".into())),
            &PropExpr::Literal(UiValue::Str("50%".into())),
            &PropExpr::Literal(UiValue::Color(Color::from_srgb8(250, 202, 222, 255)))
        ]
    );
    let source = format!(
        "template Main {{ {}{} }}",
        "box {".repeat(10_000),
        "}".repeat(10_000)
    );
    let error = parse_blueprint(&source).unwrap_err();
    assert!(
        error
            .diagnostics
            .iter()
            .any(|item| item.message.contains("nesting depth")),
        "{error}"
    );
}
