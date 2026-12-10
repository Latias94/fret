use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, UiAction, UiTree, ValueEdit,
    layout::{AxisSizing, Length},
};
use fret_data::{
    BlueprintNode, DataStore, UiBlueprint, UiValue,
    omega::{OmegaBundle, OmegaMountOptions},
    parse_blueprint, parse_blueprint_with_file_id,
    patch::mount_blueprint,
};
use fret_loader::{EXTERN_FLAG_READONLY, EntryPortKind, blake3_64};
use fret_render::Color;
use fret_syntax::ast::{self, AstNode};

fn declaration<'a>(ui: &'a UiBlueprint, tag: &str) -> &'a BlueprintNode {
    ui.declarations(tag).next().unwrap()
}

#[test]
fn parses_hud_and_editor_blueprints() {
    let hud = parse_blueprint(
        r#"@fret(1)
extern readonly health: Int = "player.health"
action pause() = "hud.pause"
skin Hud { opacity: 0.8 }
export component PlayerHud() {
    row &panel(skin: Hud) {
        text &health_label(f"Health {health}")
        button &pause_button { on click => emit pause(); text("Pause") }
    }
}
"#,
    )
    .unwrap();
    let editor = parse_blueprint(
        r#"@fret(1)
extern name: String = "editor.name"
export component EditorWorkspace() {
    grid { text_input &editor(value <=> name using .enter) }
}
"#,
    )
    .unwrap();
    for (blueprint, name) in [(&hud, "PlayerHud"), (&editor, "EditorWorkspace")] {
        let component = declaration(blueprint, "component");
        assert_eq!(component.arg(0).unwrap().as_str(), Some(name));
        assert!(component.exported);
    }
    let manifest = hud.extract_manifest().unwrap();
    assert_eq!(manifest.actions[0].name, "hud.pause");
    assert_eq!(manifest.read_paths[0].name, "player.health");
    assert!(manifest.write_paths.is_empty());

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let health = store.path("player.health");
    let name = store.path("editor.name");
    assert!(store.set(health, 90.into()));
    assert!(store.set(name, "Scene".into()));
    let hud = mount_blueprint(&mut tree, &mut store, hud, "PlayerHud", None).unwrap();
    let editor = mount_blueprint(&mut tree, &mut store, editor, "EditorWorkspace", None).unwrap();
    assert_eq!(
        tree.style(hud.named_node("panel").unwrap())
            .unwrap()
            .opacity,
        0.8
    );
    assert_eq!(
        tree.text_content(hud.named_node("health_label").unwrap())
            .unwrap()
            .as_str(),
        "Health 90"
    );
    assert_eq!(
        tree.text_content(editor.named_node("editor").unwrap())
            .unwrap()
            .as_str(),
        "Scene"
    );
}

#[test]
fn retains_skin_order_and_value_spans() {
    let source = r##"@fret(1)
// café
tokens Palette { height: Length = 28px }
skin Panel {
    w: clamp(10px, 50%, 100vw)
    h: $Palette.height
    bg: #18181bcc
    @transition(prop: .bg, duration: 200ms, curve: .linear)
}
export component Main() { row(skin: Panel) }
"##;
    let ui = parse_blueprint_with_file_id(source, 27).unwrap();
    let component = declaration(&ui, "component");
    assert_eq!(component.span.file_id, 27);
    assert_eq!(
        component.span.start,
        source.find("export component").unwrap()
    );
    assert_eq!(ui.source_snapshot(27).unwrap().bytes(), source.as_bytes());

    let parsed = fret_syntax::parse(source);
    assert!(parsed.diagnostics().is_empty());
    let module = ast::Module::cast(parsed.root()).unwrap();
    let skin = module.skins().next().unwrap();
    let body = skin.body().unwrap();
    let values: Vec<_> = body
        .items()
        .filter_map(|item| ast::Property::cast(item.syntax().clone()))
        .map(|prop| prop.value().unwrap().syntax().range())
        .collect();
    for (range, lexeme) in
        values
            .iter()
            .zip(["clamp(10px, 50%, 100vw)", "$Palette.height", "#18181bcc"])
    {
        let start = source.find(lexeme).unwrap();
        assert_eq!(
            (range.start as usize, range.end as usize),
            (start, start + lexeme.len())
        );
    }
    assert_eq!(values.len(), 3);
    let directive = body
        .items()
        .find_map(|item| ast::Directive::cast(item.syntax().clone()))
        .unwrap();
    let attachment = directive.attachment().unwrap();
    let duration = attachment.payload().unwrap().arguments().nth(1).unwrap();
    let range = duration.value().unwrap().syntax().range();
    assert_eq!(&source[range.start as usize..range.end as usize], "200ms");
}

#[test]
fn manifest_pins_declared_host_capabilities_and_the_verified_bus() {
    let source = r#"@fret(1)
extern readonly hp: Int = "player.hp"
extern readonly bonus: Int = "player.bonus"
extern name: String = "player.name"
action rename() = "hud.rename"
computed total: Int = hp + bonus
component Caption(title: String) { text(title) }
export component Hud() {
    Caption(title: f"{name} ({total})")
    text_input(value <=> name) { on change => emit rename() }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let manifest = blueprint.extract_manifest().unwrap();
    let reads: Vec<_> = manifest
        .read_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(reads, ["player.hp", "player.bonus", "player.name"]);
    let [write] = manifest.write_paths.as_slice() else {
        panic!("expected a writable extern")
    };
    assert_eq!(write.name, "player.name");
    assert_eq!(
        source[write.span.start..write.span.start + write.span.len].trim_end(),
        r#"extern name: String = "player.name""#
    );
    assert_eq!(manifest.actions[0].name, "hud.rename");

    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let bus = bundle.host_bus().unwrap();
    assert_eq!(bus.header.extern_count, 3);
    for (index, (key, flags)) in [
        ("player.bonus", EXTERN_FLAG_READONLY),
        ("player.hp", EXTERN_FLAG_READONLY),
        ("player.name", 0),
    ]
    .into_iter()
    .enumerate()
    {
        let extern_ = bus.extern_slot(index).unwrap();
        assert_eq!(extern_.key_hash, blake3_64(key.as_bytes()));
        assert_eq!(extern_.flags, flags);
    }
    assert_eq!(bus.header.action_count, 1);
    assert_eq!(bus.action(0).unwrap().key_hash, blake3_64(b"hud.rename"));
}

#[test]
fn literal_strings_and_typed_lengths_colors_and_durations_keep_their_kinds() {
    let bundle = OmegaBundle::compile_single_module(
        r##"@fret(1)
state channel: String = "#facade"
state progress: String = "50%"
state paint: Color = #80402080
state delay: Duration = 10000ms
export component Main() {
    out sample_delay: Duration = delay
    col &panel(w: 50%, pad_start: 12px, margin_end: -2px, bg: paint) {
        text(channel)
        text(progress)
        text("100vw")
        text("safe-start")
        text("180ms")
        text("#1")
        text("es")
    }
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut DataStore::new(), Default::default())
        .unwrap();
    let panel = mount.named_node("panel").unwrap();
    let labels: Vec<_> = tree
        .children(panel)
        .iter()
        .map(|&id| tree.text_content(id).unwrap().as_str())
        .collect();
    assert_eq!(
        labels,
        ["#facade", "50%", "100vw", "safe-start", "180ms", "#1", "es"]
    );
    let style = tree.style(panel).unwrap();
    assert_eq!(style.w, Some(AxisSizing::Percent(50.0)));
    assert_eq!(style.padding.start, Length::Px(12.0));
    assert_eq!(style.margin.end, Length::Px(-2.0));
    assert_eq!(style.background, Color::from_srgb8(128, 64, 32, 128));
    let port = mount
        .entry_ports()
        .iter()
        .find(|port| port.port_kind == EntryPortKind::Out)
        .unwrap();
    assert_eq!(mount.output(port.port_id), Some(&UiValue::F64(10_000.0)));
}

#[test]
fn reports_invalid_color_at_its_literal_span() {
    let source = "@fret(1)\nexport component Main() { row(bg: #12345) }";
    let error = parse_blueprint_with_file_id(source, 28).unwrap_err();
    assert_eq!(error.span.file_id, 28);
    assert_eq!(
        &source[error.span.start..error.span.start + error.span.len],
        "#12345"
    );
    assert!(error.message.contains("color"), "{error}");
}

#[test]
fn structural_entries_keep_computed_strings_and_lexical_loop_arguments() {
    let source = r#"@fret(1)
struct Row { id: Int, name: String }
extern readonly visible: Bool
extern readonly rows: List<Row>
extern readonly name: String = "host.name"
extern edit: String = "host.edit"
computed greeting: String = "Keep {verbatim}"
component Card(title: String, suffix: String = "default") { text(f"{title} {suffix}") }
export component Main() {
    text &greeting_label(greeting)
    if visible {
        col &body {
            for row in rows key row.id { Card(title: f"'{row.name}' {name}") }
            text_input &field(value <=> edit)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [visible, rows, name, edit] =
        ["visible", "rows", "host.name", "host.edit"].map(|key| store.path(key));
    assert!(store.set(visible, true.into()));
    assert!(store.set(
        rows,
        UiValue::List([UiValue::List([1.into(), "first".into()].into())].into())
    ));
    assert!(store.set(name, "Ada".into()));
    assert!(store.set(edit, "Draft".into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let greeting = mount.named_node("greeting_label").unwrap();
    let body = mount.named_node("body").unwrap();
    let field = mount.named_node("field").unwrap();
    let caption = tree.children(body)[0];
    assert_eq!(
        tree.text_content(greeting).unwrap().as_str(),
        "Keep {verbatim}"
    );
    assert_eq!(
        tree.text_content(caption).unwrap().as_str(),
        "'first' Ada default"
    );
    assert_eq!(tree.text_content(field).unwrap().as_str(), "Draft");
    assert!(store.set(name, "Lin".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(body), [caption, field]);
    assert_eq!(
        tree.text_content(caption).unwrap().as_str(),
        "'first' Lin default"
    );
    assert!(store.set(visible, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(body).unwrap().display_mode,
        fret_core::layout::DisplayMode::None
    );
}

#[test]
fn required_inout_parameters_route_edits_to_the_calling_path() {
    let source = r#"@fret(1)
extern name: String = "player.name"
component Field(inout! target: String) { text_input(value <=> target) }
component Form(inout! field: String) { Field(target <=> field) }
export component Main() { Form &form(field <=> name) }
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let manifest = blueprint.extract_manifest().unwrap();
    assert_eq!(manifest.write_paths.len(), 1);
    assert_eq!(manifest.write_paths[0].name, "player.name");

    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("player.name");
    assert!(store.set(path, "Initial".into()));
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[path],
                ..Default::default()
            },
        )
        .unwrap();
    let field = mount.named_node("form").unwrap();
    assert_eq!(mount.node_write_binding(field, "value").unwrap().path, path);
    assert!(tree.edit_bound_value(
        field,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::from("updated")),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        },
    ));
    assert!(matches!(
        store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::SetPath { path: bound, mode: EditMode::Absolute(value), .. }]
            if *bound == path && value.as_str() == Some("updated")
    ));
}

#[test]
fn a_free_write_cannot_capture_a_callers_loop_binding() {
    let source = r#"@fret(1)
struct Item { id: Int, label: String }
extern items: List<Item>
component Field() { text_input(value <=> row.label) }
export component Main() { for row in items key row.id { Field() } }
"#;
    let error = parse_blueprint(source).unwrap_err();
    let diagnostic = error
        .diagnostics
        .iter()
        .find(|diag| diag.message == "E407: unknown writable place `row`")
        .unwrap_or_else(|| panic!("{error}"));
    assert_eq!(diagnostic.span.start, source.find("row.label").unwrap());
}

#[test]
fn selected_entries_keep_independent_arguments_and_output_ports() {
    let source = r#"@fret(1)
extern name: String = "editor.name"
extern alias: String = "editor.alias"
extern readonly hint: String = "editor.hint"
extern inactive: String = "inactive.value"
component Field(inout! target: String, hint: String) {
    col { text_input(value <=> target); text(hint) }
}
component Wrapper(inout! value: String, label: String) { Field(target <=> value, hint: label) }
export component Inactive() {
    out selected: String = inactive
    Wrapper &field(value <=> inactive, label: "Inactive")
}
export component Main() {
    out selected: String = name
    Wrapper &first(value <=> name, label: hint)
    Wrapper &second(value <=> alias, label: "provided")
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    for entry in ["Main", "Inactive"] {
        let manifest = program.manifest(entry).unwrap();
        assert_eq!(manifest.templates.len(), 1);
        assert_eq!(manifest.templates[0].name, entry);
    }
    assert!(program.manifest("Missing").is_err());
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let paths = [
        "editor.name",
        "editor.alias",
        "editor.hint",
        "inactive.value",
    ]
    .map(|key| store.path(key));
    for (path, value) in paths.into_iter().zip(["Scene", "Alias", "Hint", "Other"]) {
        assert!(store.set(path, value.into()));
    }
    let options = OmegaMountOptions {
        extern_paths: &paths,
        ..Default::default()
    };
    for (entry, fields, selected) in [
        (
            "Main",
            &[
                ("first", paths[0], "Scene", "Hint"),
                ("second", paths[1], "Alias", "provided"),
            ][..],
            "Scene",
        ),
        (
            "Inactive",
            &[("field", paths[3], "Other", "Inactive")][..],
            "Other",
        ),
    ] {
        let mount = bundle.mount(entry, &mut tree, &mut store, options).unwrap();
        let [output] = mount.entry_ports() else {
            panic!("expected one output")
        };
        assert_eq!(output.comp_name_hash, blake3_64(entry.as_bytes()));
        assert_eq!(output.port_name_hash, blake3_64(b"selected"));
        assert_eq!(mount.output(output.port_id), Some(&selected.into()));
        for &(handle, path, value, hint) in fields {
            let [field, label] = tree.children(mount.named_node(handle).unwrap()) else {
                panic!("expected field and hint")
            };
            assert_eq!(
                mount.node_write_binding(*field, "value").unwrap().path,
                path
            );
            assert_eq!(tree.text_content(*field).unwrap().as_str(), value);
            assert_eq!(tree.text_content(*label).unwrap().as_str(), hint);
        }
    }
}

#[test]
fn parameter_defaults_are_evaluated_only_at_calls_that_use_them() {
    let source = r#"@fret(1)
extern readonly default_name: String = "editor.default_name"
extern readonly name: String = "editor.name"
component Field(target: String = default_name) { text(target) }
export component Main() { Field &defaulted(); Field &provided(target: name) }
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [default_name, name] = ["editor.default_name", "editor.name"].map(|key| store.path(key));
    assert!(store.set(default_name, "Untitled".into()));
    assert!(store.set(name, "Scene".into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[default_name, name],
                ..Default::default()
            },
        )
        .unwrap();
    let defaulted = mount.named_node("defaulted").unwrap();
    let provided = mount.named_node("provided").unwrap();
    assert_eq!(tree.text_content(defaulted).unwrap().as_str(), "Untitled");
    assert_eq!(tree.text_content(provided).unwrap().as_str(), "Scene");
    assert!(store.set(default_name, "New document".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.text_content(defaulted).unwrap().as_str(),
        "New document"
    );
    assert_eq!(tree.text_content(provided).unwrap().as_str(), "Scene");
}

#[test]
fn verified_asset_and_action_tables_keep_same_named_entries() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'entries'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[assets]\ninclude = ['assets/accept.png']\n");
    fs.insert_bytes(
        "assets/accept.png",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02".to_vec(),
    );
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
action accept() = "assets/accept.png"
export component Main() {
    image("assets/accept.png")
    button { on click => emit accept() }
}
"#,
    );
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let bus = bundle.host_bus().unwrap();
    assert_eq!(bus.header.action_count, 1);
    assert_eq!(
        bus.action(0).unwrap().key_hash,
        blake3_64(b"assets/accept.png")
    );
    assert_eq!(bundle.asset_count(), 1);
    let asset = bundle.asset(0).unwrap();
    assert_eq!(bundle.string(asset.path_id), Some("assets/accept.png"));
    assert_eq!(asset.kind, 2);
}

#[test]
fn rejects_valueless_tokens_at_the_token_span() {
    for source in [
        "@fret(1)\ntokens Palette { accent: Color = ; }",
        "@fret(1)\ntokens Palette { accent: Color = #fff }\ntheme dark for Palette { accent = ; }",
    ] {
        let error = parse_blueprint_with_file_id(source, 8).unwrap_err();
        assert_eq!(error.span.file_id, 8);
        assert_eq!(error.span.start, source.rfind(';').unwrap());
    }
}

#[test]
fn reports_syntax_errors_with_locations() {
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
