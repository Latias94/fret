use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, UiAction, UiTree, ValueEdit, layout::Length,
};
use fret_data::blueprint::{PropExpr, SourceSpan, parse_blueprint, parse_blueprint_with_file_id};
use fret_data::{BlueprintNode, DataStore, UiBlueprint, UiValue, patch::mount_blueprint};
use fret_render::Color;

fn declaration<'a>(ui: &'a UiBlueprint, tag: &str) -> &'a BlueprintNode {
    ui.declarations(tag).next().unwrap()
}

#[test]
fn parses_hud_and_editor_native_blueprints() {
    let hud = parse_blueprint(
        r#"@fret(1)
extern health: Int = "player.health"
action pause() = "hud.pause"
style (.hud) { opacity: 0.8 }
template PlayerHud {
    row {
        class: "hud"
        text { value: f"Health {health}" }
        button("Pause") { on click => emit pause() }
    }
}
"#,
    )
    .unwrap();
    let editor = parse_blueprint(
        r#"@fret(1)
extern name: String = "editor.name"
template EditorWorkspace {
    grid { text_input { value <=> name using enter } }
}
"#,
    )
    .unwrap();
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
fn retains_style_order_and_native_value_spans() {
    let source = r#"// café
@fret(1)
style (&main) {
    @transition(bg, 200ms, "linear")
    width: 50%
    max-width: 100vw
    height: $(ui::height)
    bg: #18181bcc
}
"#;
    let ui = parse_blueprint_with_file_id(source, 27).unwrap();
    let style = declaration(&ui, "style");
    assert_eq!(style.span.file_id, 27);
    assert_eq!(style.span.start, source.find("style").unwrap());
    assert_eq!(style.arg(0).unwrap().as_str(), Some("&main"));
    let [transition, width, max_width, height, background] = style.children.as_slice() else {
        panic!("expected five style declarations");
    };
    assert_eq!(transition.arg(0).unwrap().as_str(), Some("bg"));
    assert_eq!(transition.arg(2).unwrap().as_str(), Some("linear"));
    let duration = transition.arg(1).unwrap();
    for (entry, lexeme) in [
        (duration, "200ms"),
        (width.arg(0).unwrap(), "50%"),
        (max_width.arg(0).unwrap(), "100vw"),
        (height.arg(0).unwrap(), "$(ui::height)"),
        (background.arg(0).unwrap(), "#18181bcc"),
    ] {
        assert_eq!(
            entry.span,
            SourceSpan {
                file_id: 27,
                start: source.find(lexeme).unwrap(),
                len: lexeme.len()
            }
        );
    }
    assert_eq!(duration.value, PropExpr::Literal(UiValue::F64(200.0)));
    assert_eq!(
        height.arg(0).unwrap().value,
        PropExpr::Token("$ui::height".into())
    );
}

#[test]
fn manifest_collects_external_paths_and_reference_sites() {
    let source = r#"
@fret(1)

action rename() = "rename"
computed total: Value = hp + bonus
template Card {
    param title: String
    text {
        value: title
        caption: t("hud.title")
    }
}
template Hud {
    for row in (rows) key (row.id) {
        Card(title: f"{row.name} ({hp})")
    }
    input {
        value <=> name
        on edit => emit rename()
        texture: "100vw"
    }
    sprite {
        texture: "asset://sprites/hero.png"
    }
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
    assert_eq!(text, "name");
    assert_eq!(manifest.actions[0].name, "rename");
    assert_eq!(manifest.assets.len(), 1);
    assert_eq!(manifest.assets[0].name, "asset://sprites/hero.png");
}

#[test]
fn coerces_units_and_colors_in_value_contexts_only() {
    let ui = parse_blueprint(
        r##"
@fret(1)

style (card) {
    background: #ff0000
    locale: "es"
}
@tokens {
    spanish: "es"
    suffix: "ems"
    dash: "-s"
    dot: ".%"
}
state delay: Duration = 10000ms
template Main {
    text {
        value: "50%"
        font-family: "100vw"
        locale: "es"
    }
    button {
        value: "safe-start"
        aria-label: "#ff0000"
    }
    text_input {
        value: "180ms"
        haptic: "1s"
    }
    box {
        placeholder: "#1"
        width: 50%
        padding-start: 12px
        padding-end: -2px
    }
}
"##,
    )
    .unwrap();
    let [text, button, input, container] = declaration(&ui, "template").children.as_slice() else {
        panic!("expected four roots")
    };
    for (node, props) in [
        (
            text,
            &[("value", "50%"), ("font-family", "100vw"), ("locale", "es")][..],
        ),
        (
            button,
            &[("value", "safe-start"), ("aria-label", "#ff0000")],
        ),
        (input, &[("value", "180ms"), ("haptic", "1s")]),
    ] {
        for &(name, expected) in props {
            assert_eq!(node.prop(name).unwrap().as_str(), Some(expected));
        }
    }
    assert_eq!(container.prop("placeholder").unwrap().as_str(), Some("#1"));
    for (name, length) in [
        ("width", Length::Percent(50.0)),
        ("padding-start", Length::Px(12.0)),
        ("padding-end", Length::Px(-2.0)),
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
@fret(1)

style (meter) {
    padding-label: "50%"
}
template Main {
    meter {
        fill: #80402080
        padding-mode: "safe-start"
        margin-note: "#waiting"
        inset-note: "1s"
    }
}
    "##;
    let ui = parse_blueprint(source).unwrap();
    let fill = declaration(&ui, "template").children[0]
        .prop("fill")
        .unwrap();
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

    let invalid = "@fret(1)\ntemplate Main { meter { fill: #12345; } }";
    let error = parse_blueprint_with_file_id(invalid, 28).unwrap_err();
    assert_eq!(error.span.file_id, 28);
    let range = error.span.start..error.span.start + error.span.len;
    assert_eq!(invalid[range].trim(), "#12345");
    assert!(error.message.contains("invalid color"));
}

#[test]
fn manifest_compiles_structural_entries_and_templates_in_their_own_modes() {
    let ui = parse_blueprint(
        r#"
@fret(1)

computed greeting: Value = "Keep {verbatim}"
template Main {
    if (visible) {
        for row in (rows) key (row.id) {
            text {
                value: f"'{row.name}' {host.name} "
            }
        }
        text_input {
            value <=> host.edit
        }
    }
}
"#,
    )
    .unwrap();
    let condition = &declaration(&ui, "template").children[0];
    let rows = &condition.children[0];
    let edit = &condition.children[1];
    for (entry, code) in [
        (declaration(&ui, "computed").arg(1), r#""Keep {verbatim}""#),
        (condition.arg(0), "visible"),
        (rows.prop("in"), "rows"),
    ] {
        assert_eq!(
            entry.unwrap().value,
            PropExpr::NativeExpression(code.into())
        );
    }
    assert_eq!(
        edit.prop("bind:value").unwrap().value,
        PropExpr::Expression("host.edit".into())
    );
    assert_eq!(
        rows.children[0].prop("value").unwrap().value,
        PropExpr::NativeExpression(r#"f"'{row.name}' {host.name} ""#.into())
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
fn manifest_uses_declared_template_parameters_and_scopes_loop_reads() {
    let ui = parse_blueprint(
        r#"
@fret(1)

template Card {
    param title: String
    param optional: String = optional_value
    text {
        value: f"{title} {optional} {row.name}"
    }
}
template Page {
    Card(title: host.name, optional: "provided")
    for row in (rows) key (row.id) {
        Card(title: row.name)
    }
    text {
        value: row.name
    }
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
        [
            "optional_value",
            "row.name",
            "host.name",
            "rows",
            "row.name"
        ]
    );
}

#[test]
fn manifest_traces_writable_parameters_to_the_calling_path() {
    let source = r#"
@fret(1)

extern name: String = "player.name"
template Field {
    param inout! target: String
    text_input {
        value <=> target
    }
}
template Form {
    param inout! field: String
    Field(target <=> field)
}
template Main {
    Form(field <=> name)
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let manifest = blueprint.extract_manifest().unwrap();
    let [write] = manifest.write_paths.as_slice() else {
        panic!("expected one write: {:?}", manifest.write_paths);
    };
    assert_eq!(write.name, "player.name");
    assert_eq!(
        source[write.span.start..write.span.start + write.span.len].trim(),
        "name"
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
        @fret(1)

        template Field {
            text_input {
                value <=> row.label
            }
        }
        template Main {
            for row in (items) key (row.id) {
                Field()
            }
        }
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
@fret(1)

action commit() = "commit"
template Field {
    param inout! target: String
    param hint: String?
    text_input {
        value <=> target
        on change => emit commit()
    }
    text {
        value: hint
    }
}
template Wrapper {
    param inout! value: String
    param label: String?
    Field(target <=> value, hint: label)
}
template Inactive {
    Wrapper(value <=> inactive.value, label: label)
}
template Main {
    Wrapper(value <=> editor.name, label: editor.hint)
    Wrapper(value <=> editor.alias, label: "provided")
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
        assert_eq!(text.trim(), write.name);
    }
    assert_eq!(main.actions.len(), 2);
    assert!(main.actions.iter().all(|action| action.name == "commit"));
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
    assert!(field.write_paths.is_empty());
    assert_eq!(module.manifest("Main").unwrap(), main);
    assert!(module.manifest("Missing").is_err());
}

#[test]
fn compiled_manifest_uses_parameter_defaults_only_at_calls_that_need_them() {
    let blueprint = parse_blueprint(
        r#"
        @fret(1)

        template Field {
            param inout target: Value = editor.default_name
            text_input {
                value: target
            }
        }
        template Provided {
            Field(target: editor.name)
        }
        template Main {
            Field()
        }
        "#,
    )
    .unwrap();
    let module = blueprint.compile(&[]).unwrap();
    for (template, name) in [("Provided", "editor.name"), ("Main", "editor.default_name")] {
        let manifest = module.manifest(template).unwrap();
        let [read] = manifest.read_paths.as_slice() else {
            panic!("unexpected reads: {:?}", manifest.read_paths)
        };
        assert_eq!(read.name, name);
        assert!(manifest.write_paths.is_empty());
    }
}

#[test]
fn manifest_keeps_both_roles_of_asset_action_entries() {
    use fret_data::BlueprintEntry;
    use fret_data::asset::AssetRef;

    let mut source = parse_blueprint(
        r#"
@fret(1)

action accept() = "accept"
template Main {
    Button()
}
template Button {
    button
}
"#,
    )
    .unwrap();
    // Integration tests reach legacy action entries through the blueprint AST.
    source.native = false;
    let button = &mut source.declarations[2].children[0];
    button.entries = [BlueprintEntry {
        name: Some("on-click".into()),
        value: PropExpr::Asset(AssetRef::new("accept").unwrap()),
        annotation: None,
        span: button.span,
    }]
    .into();
    let document = source.extract_manifest().unwrap();
    let entry = source.compile(&[]).unwrap().manifest("Main").unwrap();
    assert_eq!(entry.actions, document.actions);
    assert_eq!(entry.assets, document.assets);
    assert_eq!(entry.actions.len(), 2);
    assert!(entry.actions.iter().all(|action| action.name == "accept"));
    let [asset] = entry.assets.as_slice() else {
        panic!("expected one action asset");
    };
    assert!(entry.actions.contains(asset));
}

#[test]
fn rejects_native_event_properties() {
    for property in [r#"on-click: "accept""#, r#"arg: "ready""#] {
        let source = format!("@fret(1)\ntemplate Main {{ button {{ {property} }} }}");
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.contains("use an on handler"), "{error}");
        assert_eq!(error.span.start, source.find(property).unwrap());
    }
}

#[test]
fn rejects_valueless_tokens_at_the_token_span() {
    for source in [
        "@fret(1)\n@tokens { accent:; }",
        "@fret(1)\ntheme dark { @tokens { accent:; } }",
    ] {
        let error = parse_blueprint_with_file_id(source, 8).unwrap_err();
        let span = error.span;
        assert_eq!(span.file_id, 8);
        assert_eq!(span.start, source.rfind(';').unwrap());
    }
}

#[test]
fn reports_native_syntax_errors_with_locations() {
    let source = "@fret(1)\n// café\ntemplat Main {}\n";
    let error = parse_blueprint_with_file_id(source, 7).unwrap_err();
    let diagnostic = &error.diagnostics[0];
    assert_eq!(
        (diagnostic.span.file_id, diagnostic.line, diagnostic.column),
        (7, 3, 1)
    );
    assert_eq!(diagnostic.snippet, "templat Main {}");
    assert!(error.to_string().contains("templat Main {}\n^"));
}

#[test]
fn state_literals_keep_their_kind_and_deep_documents_are_rejected() {
    let source = r##"@fret(1)
state channel: String = "#facade"; state progress: String = "50%"; state theme: Color = #facade"##;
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
        "@fret(1)\ntemplate Main {{ {}{} }}",
        "box {".repeat(10_000),
        "}".repeat(10_000)
    );
    let error = parse_blueprint(&source).unwrap_err();
    assert!(
        error
            .diagnostics
            .iter()
            .any(|item| item.message.contains("delimiter depth limit")),
        "{error}"
    );
}
