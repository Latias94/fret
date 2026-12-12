use std::{
    path::Path,
    process::{Command, Output},
};

use fret_core::{
    ChangeSource, EventKind, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};
use serde_json::Value;

const FRET: &str = env!("CARGO_BIN_EXE_fret");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

fn run(args: &[&str]) -> Output {
    Command::new(FRET)
        .current_dir(FIXTURES)
        .args(args)
        .output()
        .unwrap()
}

fn success(output: &Output) -> &str {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout).unwrap()
}

#[test]
fn check_fix_applies_parser_and_property_edits_in_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("main.fret");
    let original =
        "@fret(1)\nexport component Main() { row { text('Hello'); row(opacit: 0.7) } }\n";
    std::fs::write(&source, original).unwrap();
    let output = Command::new(FRET)
        .current_dir(dir.path())
        .args(["check", "main.fret", "--fix", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(source).unwrap(),
        original
            .replace("'Hello'", "\"Hello\"")
            .replace("opacit:", "opacity:")
    );
}

#[test]
fn check_and_fmt_share_fill_diagnostic_codes() {
    let dir = tempfile::tempdir().unwrap();
    let declarations = r#"@fret(1)
component Field() {
    row {
        slot
        slot editor(label: "Field", hint: "Edit")
    }
}
"#;
    let run = |args: &[&str]| {
        Command::new(FRET)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    for package in [false, true] {
        if package {
            std::fs::write(
                dir.path().join("fret.toml"),
                "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
            )
            .unwrap();
        }
        for (binder, expected) in [
            ("editor()", Some(("E410", "omit parentheses"))),
            ("editor(/* c */)", Some(("E410", "omit parentheses"))),
            ("editor(label: x, y)", Some(("E101", "cannot mix"))),
            (
                "editor(label: x, label: x)",
                Some(("E410", "duplicate slot payload field")),
            ),
            (
                "editor(label: x, hint: x)",
                Some(("E207", "duplicate local binder")),
            ),
            ("editor", None),
            ("editor(label: title)", None),
        ] {
            let body = if binder == "editor(label: title)" {
                "text(title)"
            } else {
                "text(\"Edit\")"
            };
            let source = format!(
                "{declarations}\nexport component Main() {{ Field() {{ fill {{ frame }}; fill {binder} {{ {body} }} }} }}\n"
            );
            std::fs::write(dir.path().join("main.fret"), source).unwrap();
            let checked = run(&["check", "main.fret", "--format", "json"]);
            let formatted = run(&["fmt", "main.fret", "--output", "formatted.fret"]);
            if let Some((code, message)) = expected {
                assert!(!checked.status.success());
                let diagnostics: Vec<Value> = serde_json::from_slice(&checked.stdout).unwrap();
                let [issue] = diagnostics.as_slice() else {
                    panic!("{binder}: {diagnostics:#?}");
                };
                assert_eq!(issue["code"], code, "{binder}: {issue}");
                assert!(
                    issue["message"].as_str().unwrap().contains(message),
                    "{issue}"
                );
                assert!(!formatted.status.success());
                let error = String::from_utf8(formatted.stderr).unwrap();
                assert!(
                    error.contains(&format!("[{code}]")) && error.contains(message),
                    "{error}"
                );
            } else {
                success(&checked);
                success(&formatted);
            }
        }
    }
}

#[test]
fn app_check_reports_fill_syntax_errors_in_unlinked_sources() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("fret.toml"),
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("main.fret"),
        "@fret(1)\nexport component App() { frame }\n",
    )
    .unwrap();

    let check = |path| {
        let output = Command::new(FRET)
            .current_dir(dir.path())
            .args(["check", path, "--format", "json"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{path}: {output:?}");
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap()
    };
    let mut expected = Vec::new();
    for (file, binders, code, message) in [
        (
            "named.fret",
            "label: x, label: y",
            "E410",
            "duplicate slot payload field",
        ),
        ("positional.fret", "x, x", "E207", "duplicate local binder"),
    ] {
        std::fs::write(
            dir.path().join(file),
            format!(
                "@fret(1)\ncomponent Field() {{ row {{ slot editor(label: \"Name\", hint: \"Edit\") }} }}\n\
                 export component Unlinked() {{ Field() {{ fill editor({binders}) {{ frame }} }} }}\n"
            ),
        )
        .unwrap();
        let diagnostics = check(file);
        let [item] = diagnostics.as_slice() else {
            panic!("{file}: {diagnostics:?}");
        };
        assert_eq!(item["code"], code);
        assert_eq!(item["uri"], file);
        assert!(
            item["message"].as_str().unwrap().contains(message),
            "{item}"
        );
        expected.extend(diagnostics);
    }
    assert_eq!(check("."), expected);
}

#[test]
fn check_fix_uses_the_requested_package_and_its_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = root.join("app");
    let panel = root.join("panel");
    let app_source = "@fret(1)\nexport component Main() { text('Unchanged') }\n";
    let panel_source = "@fret(1)\nexport component Panel() { text('Fixed') }\n";
    for (package, entry, source) in [(&app, "main", app_source), (&panel, "panel", panel_source)] {
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(package.join(format!("src/{entry}.fret")), source).unwrap();
    }
    std::fs::write(
        app.join("fret.toml"),
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[controls]\ncatalog = 'absent.json'\n",
    ).unwrap();
    std::fs::write(
        panel.join("fret.toml"),
        "[package]\nname = '@vendor/panel'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/panel.fret'\n[controls]\ncatalog = 'panel.json'\n",
    ).unwrap();
    std::fs::write(panel.join("panel.json"), "[]").unwrap();
    let check = |options: &[&str]| {
        Command::new(FRET)
            .current_dir(&app)
            .args([
                "check",
                "@vendor/panel/src/panel.fret",
                "--package",
                "@vendor/panel=../panel",
                "--format",
                "json",
            ])
            .args(options)
            .output()
            .unwrap()
    };
    let before = check(&[]);
    assert!(!before.status.success());
    let diagnostics: Vec<Value> = serde_json::from_slice(&before.stdout).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|item| item["uri"] == "@vendor/panel/src/panel.fret"),
        "{diagnostics:?}"
    );
    success(&check(&["--fix"]));
    assert_eq!(
        std::fs::read_to_string(app.join("src/main.fret")).unwrap(),
        app_source
    );
    assert_eq!(
        std::fs::read_to_string(panel.join("src/panel.fret")).unwrap(),
        panel_source.replace('\'', "\"")
    );
}

#[test]
fn check_reports_syntax_errors_in_a_requested_unreferenced_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("fret.toml"),
        "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.fret"),
        "@fret(1)\nexport component Main() { row }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/unused.fret"),
        "@fret(1)\ncomponent Broken(\n",
    )
    .unwrap();
    let output = Command::new(FRET)
        .current_dir(root)
        .args(["check", "src/unused.fret", "--format", "json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let diagnostics: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|item| item["uri"] == "src/unused.fret" && item["severity"] == "error"),
        "{diagnostics:?}"
    );
}

#[test]
fn check_sandbox_reports_capabilities_and_top_module_contributions() {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        (
            "main.fret",
            r#"@fret(1)
import { Panel } from "./panel.fret"
export component Main() { col { Panel(); host_slot(key: "foreign"); box(w: 32dp, h: 32dp, backdrop_blur: 4dp) } }
"#,
        ),
        (
            "panel.fret",
            r#"@fret(1)
export skin PanelSkin { backdrop_blur: 8dp }
export component Panel() { box(w: 32dp, h: 32dp, skin: PanelSkin) }
"#,
        ),
    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let output = Command::new(FRET)
        .current_dir(dir.path())
        .args([
            "check",
            "main.fret",
            "--sandbox",
            "--max-nodes",
            "1",
            "--max-backdrop-blurs",
            "1",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let diagnostics: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    for code in ["E070_SANDBOX_NODES", "E072_SANDBOX_BLURS"] {
        let issue = diagnostics
            .iter()
            .find(|issue| issue["code"] == code)
            .unwrap_or_else(|| panic!("{diagnostics:?}"));
        let related = issue["related_spans"].as_array().unwrap();
        assert_eq!(related.len(), 2, "{issue}");
        for file in ["main.fret", "panel.fret"] {
            assert!(related.iter().any(|span| span["uri"] == file), "{issue}");
        }
    }
    let tag = diagnostics
        .iter()
        .find(|issue| issue["code"] == "E073_SANDBOX_CAPABILITY")
        .unwrap();
    assert!(tag["message"].as_str().unwrap().contains("host_slot"));
}

#[test]
fn base_control_descriptors_drive_validation_generation_and_schema() {
    let fixture = "base_controls.fret";
    let checked = run(&["check", fixture, "--schema-json"]);
    let schema: Value = serde_json::from_str(success(&checked)).unwrap();
    for (name, focus, signal) in [
        ("toggle", "trigger", "data-state"),
        ("tabs", "tab", "data-active"),
        ("drag_number", "input", "data-scrubbing"),
    ] {
        let tag = schema["tags"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tag| tag["name"] == name)
            .unwrap();
        let part = tag["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["id"] == focus)
            .unwrap();
        assert_eq!(part["min"], 1, "{tag}");
        assert_eq!(tag["focus"]["owner"], focus);
        assert_eq!(tag["focus"]["parked_input"], name == "tabs");
        assert_eq!(tag["ports"][0]["property"], "value");
        assert_eq!(tag["ports"][0]["request"], "change");
        assert!(
            tag["outputs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|output| output["key"] == signal)
        );
        if name == "tabs" {
            assert_eq!(part["key"], "item-key");
        }
    }
    let generated = run(&["bindgen", fixture]);
    let generated = success(&generated);
    assert!(generated.contains("pub const RELAY"));
    assert!(generated.contains("pub const REQUEST_RELAY"));

    let dir = tempfile::tempdir().unwrap();
    let source =
        include_str!("../fixtures/base_controls.fret").replace("as part trigger", "as part trigge");
    std::fs::write(dir.path().join("main.fret"), source).unwrap();
    let output = Command::new(FRET)
        .current_dir(dir.path())
        .args(["check", "main.fret"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("descriptor.unknown-part"));
}

#[test]
fn check_emits_deterministic_shared_descriptors_and_declarations() {
    let args = [
        "check",
        "check/valid.fret",
        "--schema-json",
        "--deny-warnings",
    ];
    let output = run(&args);
    success(&output);
    assert_eq!(output.stdout, run(&args).stdout);
    let schema: Value = serde_json::from_slice(&output.stdout).unwrap();
    let named = |group: &str, name: &str| {
        schema[group]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
    };
    assert_eq!(schema["schema_version"], 1);
    assert_eq!(named("general_props", "bg")["kind"], "Color");
    for tag in ["data_table", "data_grid", "icon", "slider"] {
        named("tags", tag);
    }
    let thumb = named("tags", "slider")["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["id"] == "thumb")
        .unwrap();
    assert_eq!(thumb["min"], 1);
    assert!(thumb["placement"].is_string());
    let panel = named("components", "Panel");
    assert_eq!(panel["source_uri"], "valid.fret");
    assert_eq!(panel["exported"], true);
    assert_eq!(panel["params"][0]["type"], "String");
    assert_eq!(panel["params"][0]["default"]["value"], r#""Open""#);
    assert_eq!(panel["slots"][0], "body");
    assert_eq!(panel["parts"][0], "surface");
    assert_eq!(
        panel["slot_signatures"],
        serde_json::json!([{"name": "body", "fields": []}])
    );
    assert_eq!(
        panel["part_contracts"],
        serde_json::json!([{"name": "surface", "capability_mask": 2}])
    );
    assert_eq!(
        named("tokens", "$panel.primary")["themes"],
        serde_json::json!(["brand"])
    );
    let skin = named("skins", "PanelSkin");
    assert_eq!(skin["params"][0]["type"], "Variant");
    assert_eq!(skin["recipe"][0]["property"], "bg");
    assert_eq!(skin["recipe"][1]["when"]["value"], "tone == .Outline");
    named("actions", "panel.open");
}

#[test]
fn check_accepts_typography_and_exports_its_property_kinds() {
    let output = run(&[
        "check",
        "check/typography.fret",
        "--schema-json",
        "--deny-warnings",
    ]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let property = |name: &str| {
        schema["general_props"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
    };
    for (name, kind) in [
        ("font_size", "Length"),
        ("font_style", "String"),
        ("color", "Color"),
        ("line_height", "RatioScale"),
    ] {
        assert_eq!(property(name)["kind"], kind, "{name}");
    }
    assert!(
        schema["skins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|skin| skin["name"] == "Label")
    );
}

#[test]
fn check_rejects_malformed_typography_values() {
    let output = run(&["check", "check/invalid_typography.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("[E205]") && error.contains("font_size: true") && error.contains('^'),
        "{error}"
    );
}

#[test]
fn check_validates_typed_quad_decoration() {
    let output = run(&[
        "check",
        "check/quad_style.fret",
        "--schema-json",
        "--deny-warnings",
    ]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let glass = schema["skins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skin| skin["name"] == "Glass")
        .unwrap();
    for property in ["bg", "border", "radius", "backdrop_blur"] {
        assert!(
            glass["recipe"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["property"] == property),
            "{glass}"
        );
    }
    let output = run(&["check", "check/invalid_quad_style.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("[E205]") && error.contains('^'), "{error}");
}

#[test]
fn check_exports_the_w2a_compositing_schema() {
    fn named<'a>(items: &'a Value, name: &str) -> &'a Value {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
    }

    let output = run(&[
        "check",
        "check/w2a_compositing.fret",
        "--schema-json",
        "--deny-warnings",
    ]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    assert_eq!(
        named(&schema["general_props"], "blend_mode")["kind"],
        "String"
    );
    assert_eq!(
        named(&schema["general_props"], "clip_path")["kind"],
        "String"
    );
    let tag = |name| named(&schema["tags"], name);
    assert_eq!(
        named(&tag("render_slot")["properties"], "id")["kind"],
        "Int"
    );
    assert_eq!(
        named(&tag("render_slot")["properties"], "id")["required"],
        true
    );
    assert_eq!(
        named(&tag("host_slot")["properties"], "key")["required"],
        true
    );
    let main = named(&schema["components"], "Main");
    assert_eq!(main["slots"], serde_json::json!(["overlay"]));
}

#[test]
fn check_rejects_invalid_w2a_compositing_and_slot_values() {
    let output = run(&["check", "check/invalid_w2a_compositing.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("[E205]") && error.contains("rotate: ") && error.contains('^'),
        "{error}"
    );

    let output = run(&["check", "check/invalid_render_slot.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("render_slot id must fit in u32"), "{error}");
    assert!(error.contains("invalid_render_slot.fret:") && error.contains('^'));
}

#[test]
fn shared_validation_reports_utf8_snippets_and_checks_hidden_branches() {
    for (file, expected) in [
        ("hidden_argument.fret", "unknown argument `lable`"),
        (
            "typed_default.fret",
            "expression type does not match its destination",
        ),
        (
            "wrong_inline_type.fret",
            "expression type does not match its destination",
        ),
        (
            "wrong_forwarded_type.fret",
            "expression type does not match its destination",
        ),
        (
            "wrong_style_property.fret",
            "unknown built-in property `algn_x`",
        ),
        (
            "wrong_style_expression.fret",
            "mutable binding is forbidden",
        ),
        (
            "wrong_element_property.fret",
            "unknown built-in property `algne_x`",
        ),
    ] {
        let file = format!("check/{file}");
        let output = run(&["check", &file]);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "{file} passed: {error}");
        assert!(
            error.contains(expected)
                && error.contains(file.trim_start_matches("check/"))
                && error.contains('^'),
            "{error}"
        );
    }
    let file = "check/undefined_token.fret";
    let output = run(&["check", file]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(
        error.contains("undefined_token.fret:8:") && error.contains("主题"),
        "{error}"
    );
    for token in ["$ui.missing", "$ui.subtree"] {
        assert!(
            error.contains(&format!("unknown token slot `{token}`")),
            "{error}"
        );
    }
    for entry in [&[][..], &["--entry", "Main"][..]] {
        let output = run(&[&["bindgen", "check/hidden_argument.fret"], entry].concat());
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr).unwrap().contains("lable"));
    }
}

#[test]
fn token_checks_resolve_lexical_slots_and_typed_theme_overrides() {
    for (file, message) in [
        ("call_site_tokens.fret", "unknown token slot `$ui.accent`"),
        (
            "explicit_light.fret",
            "theme overrides unknown token `.light_only`",
        ),
        ("projected_slot_token.fret", "unknown token schema `callee`"),
    ] {
        let output = run(&["check", &format!("check/{file}")]);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "{file} passed: {error}");
        assert!(
            error.contains("[E413]") && error.contains(message),
            "{error}"
        );
    }
    success(&run(&[
        "check",
        "check/lexical_scopes.fret",
        "--deny-warnings",
    ]));
    success(&run(&["check", "check/popup_parent_token.fret"]));
}

#[test]
fn skins_apply_through_a_reexported_part_and_forwarded_root_props() {
    success(&run(&[
        "check",
        "check/selector_forwarding.fret",
        "--deny-warnings",
    ]));
    let blueprint =
        parse_blueprint(include_str!("../fixtures/check/selector_forwarding.fret")).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let row = tree.children(mount.root())[0];
    let [keyed, forwarded]: [_; 2] = tree.children(row).try_into().unwrap();
    let style = tree.style(keyed).unwrap();
    assert_eq!(style.opacity, 0.8);
    assert_eq!(
        style.background,
        fret_render::Color::from_srgb8(0x12, 0x34, 0x56, 0xff)
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    assert_eq!(tree.layout_box_model(forwarded).unwrap().border.width, 32.0);
}

#[test]
fn schema_preserves_skins_in_each_import_namespace() {
    let output = run(&["check", "check/schema/main.fret", "--schema-json"]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let skins = schema["skins"].as_array().unwrap();
    assert_eq!(skins.len(), 2, "{skins:?}");
    for (skin, namespace) in skins.iter().zip(["left", "right"]) {
        assert_eq!(skin["namespace"], namespace);
        assert_eq!(skin["source_uri"], "shared.fret");
        assert_eq!(skin["recipe"][0]["value"]["value"], "$ui.accent");
    }
    let tokens = schema["tokens"].as_array().unwrap();
    for namespace in ["left", "right"] {
        let name = format!("${namespace}::Accents.accent");
        let token = tokens.iter().find(|token| token["name"] == name).unwrap();
        assert_eq!(token["declarations"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn schema_preserves_imported_slot_contracts_in_workspace_members() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("app/src")).unwrap();
    for (path, source) in [
        (
            "fret.toml",
            "[workspace]\nmembers = ['app']\n[workspace.lints]\nmod_compat = 'allow'\n",
        ),
        (
            "app/fret.toml",
            "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[lints]\nworkspace = true\n",
        ),
        (
            "app/src/main.fret",
            "@fret(1)\nimport { Field } from \"./field.fret\"\nexport component App() { Field() }\n",
        ),
        (
            "app/src/field.fret",
            "@fret(1)\nexport component Field() { row { slot editor(label: \"Edit\") } }\n",
        ),
    ] {
        std::fs::write(root.join(path), source).unwrap();
    }
    let output = Command::new(FRET)
        .current_dir(root)
        .args(["check", "app", "--schema-json"])
        .output()
        .unwrap();
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let field = schema["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|component| component["name"] == "Field")
        .expect("imported Field component");
    assert_eq!(
        field["slot_signatures"],
        serde_json::json!([{"name": "editor", "fields": [{"name": "label", "type": "String"}]}])
    );
}

#[test]
fn schema_resolves_dependency_facades_independently_of_cli_root() {
    for (fixture, name, uri) in [
        (
            "preview/app",
            "Form",
            "@fret_ui/app/src/components/form.fret",
        ),
        (
            "preview/studio",
            "StatusBar",
            "@fret_ui/studio/src/components/status_bar.fret",
        ),
        ("bindgen/project", "hud::Hud", "@kit/assets/src/hud.fret"),
    ] {
        let default = run(&["check", fixture, "--schema-json"]);
        let explicit = run(&["check", fixture, "--root", ".", "--schema-json"]);
        let schema: Value = serde_json::from_str(success(&default)).unwrap();
        let from_root: Value = serde_json::from_str(success(&explicit)).unwrap();
        assert_eq!(schema, from_root, "{fixture}");

        let component = schema["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("{fixture}: missing {name}"));
        assert_eq!(component["source_uri"], uri);
        let assets = schema["assets"].as_array().unwrap();
        assert!(assets.iter().any(|asset| asset["uri"] == uri), "{assets:?}");
        if name == "Form" {
            assert_eq!(
                component["slot_signatures"],
                serde_json::json!([
                    {"name": "", "fields": []},
                    {"name": "label", "fields": []},
                    {"name": "submit", "fields": []}
                ])
            );
            assert!(
                assets
                    .iter()
                    .any(|asset| asset["uri"] == "@fret_ui/app/cues/click.wav"),
                "{assets:?}"
            );
        }
    }
}

#[test]
fn schema_for_stories_includes_public_facade_aliases() {
    let output = Command::new(FRET)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["check", "registries/stories", "--schema-json"])
        .output()
        .unwrap();
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let components = schema["components"].as_array().unwrap();
    for (alias, uri) in [
        ("AppCollections", "src/app/collections.fret"),
        ("AppControls", "src/app/controls.fret"),
        ("StudioVectorScrub", "src/studio/vector_scrub.fret"),
    ] {
        let mut declaration = components
            .iter()
            .find(|entry| entry["name"] == "Story" && entry["source_uri"] == uri)
            .unwrap_or_else(|| panic!("missing Story declaration at {uri}"))
            .clone();
        declaration["name"] = alias.into();
        let forwarded = components
            .iter()
            .find(|entry| entry["name"] == alias)
            .unwrap_or_else(|| panic!("missing facade alias {alias}"));
        assert_eq!(*forwarded, declaration);
    }
}

#[test]
fn float_parameters_widen_integer_defaults_and_arguments() {
    success(&run(&["check", "check/typed_float_params.fret"]));

    let blueprint =
        parse_blueprint(include_str!("../fixtures/check/typed_float_params.fret")).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let size = store.path("host.size");
    assert!(store.set(size, UiValue::I64(24)));
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let row = tree.children(mount.root())[0];
    let [defaulted, literal, reactive]: [_; 3] = tree.children(row).try_into().unwrap();
    let press = EventKind::named("press");
    for (button, expected) in [(defaulted, 16.0), (literal, 16.0), (reactive, 24.0)] {
        assert!(tree.trigger(button, &press, ChangeSource::Mouse));
        assert!(matches!(
            store.drain_actions(&mut tree).as_slice(),
            [UiAction::Trigger { payload: Some(UiValue::F64(value)), .. }] if *value == expected
        ));
    }
    assert!(store.set(size, UiValue::I64(32)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.trigger(reactive, &press, ChangeSource::Mouse));
    assert!(matches!(
        store.drain_actions(&mut tree).as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::F64(32.0)),
            ..
        }]
    ));
}

#[test]
fn directory_validation_detects_cycles_and_promotes_source_warnings() {
    let cycle = run(&["check", "cycles"]);
    assert!(!cycle.status.success());
    assert!(
        String::from_utf8(cycle.stderr)
            .unwrap()
            .contains("[E602] cyclic import")
    );
    let args = ["check", "check/unused_style.fret"];
    let output = run(&args);
    success(&output);
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        diagnostic.matches("unused_binding").count(),
        1,
        "{diagnostic}"
    );
    assert!(diagnostic.contains("scratch"));
    assert!(
        !run(&[&args[..], &["--deny-warnings"]].concat())
            .status
            .success()
    );
}

#[test]
fn builtin_library_indexes_resolve_the_palette_from_the_authored_modules() {
    for (package, template) in [("app", "Button"), ("studio", "ToolStrip")] {
        let input = format!("@fret_ui/{package}/index.fret");
        success(&run(&["check", &input, "--builtin", "--format", "json"]));

        let component = if package == "app" {
            "button"
        } else {
            "tool_strip"
        };
        let source = format!("@fret_ui/{package}/components/{component}.fret");
        success(&run(&["check", &source, "--builtin", "--entry", template]));
    }
}

#[test]
fn standalone_package_checks_catalog_public_roles_and_respect_authored_palettes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("widgets");
    let dependency = dir.path().join("palette");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(dependency.join("src")).unwrap();
    std::fs::write(
        root.join("fret.toml"),
        r#"[package]
name = "@sample/widgets"
version = "1.0.0"
role = "library"
[exports]
"." = "src/index.fret"
[dependencies]
"@sample/palette" = { path = "../palette" }
"#,
    )
    .unwrap();
    std::fs::write(
        dependency.join("fret.toml"),
        r#"[package]
name = "@sample/palette"
version = "1.0.0"
role = "library"
[exports]
"." = "src/index.fret"
"#,
    )
    .unwrap();
    std::fs::write(
        dependency.join("src/index.fret"),
        "@fret(1)\nexport tokens Ink as ink { opacity: Number = 0.6 }\nexport theme dim for Ink { opacity = 0.5 }\n",
    )
    .unwrap();
    std::fs::write(
        dependency.join("src/private.fret"),
        "@fret(1)\nexport tokens SecretInk as hidden { opacity: Number = 0.4 }\n",
    )
    .unwrap();
    let check = || {
        Command::new(FRET)
            .current_dir(&root)
            .args(["check", "src/index.fret", "--format=json"])
            .output()
            .unwrap()
    };
    let index = root.join("src/index.fret");
    let template = "@fret(1)\nimport { ink, dim } from \"@sample/palette\"\nexport component Panel() { row(opacity: $ink.opacity) @theme(apply: dim) }\n";
    std::fs::write(&index, template).unwrap();
    success(&check());

    std::fs::write(&index, template.replace("$ink.opacity", "$ink.missing")).unwrap();
    let output = check();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("ink.missing"));

    std::fs::write(
        &index,
        template.replace("@sample/palette", "@sample/palette/private.fret"),
    )
    .unwrap();
    let output = check();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("E603"));
}

#[test]
fn builtin_galleries_emit_their_reachable_actions() {
    let scenarios: &[(&str, &str, &[&str])] = &[
        (
            "@fret_ui/app/gallery.fret",
            "Gallery",
            &[
                "fret-ui-app.command.export-png",
                "fret-ui-app.command.export-jpeg",
                "gallery.apply",
                "gallery.confirm.open",
                "gallery.export",
                "gallery.export.cancel",
                "gallery.export.confirm",
                "gallery.menu.select",
                "gallery.motion.play",
                "showcase.palette.open",
                "showcase.palette.pick",
            ],
        ),
        (
            "@fret_ui/stories/studio/workspace.fret",
            "Story",
            &[
                "fret-ui-studio.asset.choose",
                "fret-ui-studio.assets.select",
                "fret-ui-studio.color.edit",
                "fret-ui-studio.console.clear",
                "fret-ui-studio.dock.close",
                "fret-ui-studio.outliner.rename",
                "fret-ui-studio.property.copy",
                "fret-ui-studio.property.keyframe",
                "fret-ui-studio.property.reset",
                "fret-ui-studio.tools.activate",
            ],
        ),
    ];
    for (input, entry, actions) in scenarios {
        let bindings = run(&["bindgen", input, "--builtin", "--entry", entry]);
        let code = success(&bindings);
        for action in *actions {
            assert!(
                code.contains(&format!("{action:?}")),
                "missing {action} in {input}"
            );
        }
        success(&run(&["check", input, "--builtin", "--entry", entry]));
    }
    success(&run(&[
        "check",
        "@fret_ui/icons/index.fret",
        "--builtin",
        "--deny-warnings",
    ]));
}

#[test]
fn cli_resolves_scoped_overlays_and_rejects_unscoped_roots() {
    let root = Path::new(FIXTURES).join("icons_overlay");
    let package = format!("@fret_ui/icons={}", root.display());
    let args = [
        "bindgen",
        "@fret_ui/icons/index.fret",
        "--builtin",
        "--package",
        &package,
    ];
    let output = run(&args);
    assert!(success(&output).contains("OVERLAY_ACTIVATE"));
    let conflict = run(&[&args[..], &["--package", "@fret_ui=."]].concat());
    assert!(!conflict.status.success());
    assert!(
        String::from_utf8(conflict.stderr)
            .unwrap()
            .contains("expected `@org/pkg`")
    );
}

#[test]
fn cli_converts_named_dtcg_token_layers_in_both_directions() {
    let imported = run(&[
        "tokens",
        "dtcg-to-fret",
        "check/brand.json",
        "--theme",
        "brand",
    ]);
    let authored = success(&imported);
    assert!(authored.contains("export theme brand for "));
    assert!(authored.contains("primitive") && authored.contains("blue"));
    let exported = run(&[
        "tokens",
        "fret-to-dtcg",
        "check/valid.fret",
        "--theme",
        "brand",
    ]);
    let exported: Value = serde_json::from_str(success(&exported)).unwrap();
    assert_eq!(exported["primary"]["$type"], "color");
}
