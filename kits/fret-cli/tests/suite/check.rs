use std::{
    path::Path,
    process::{Command, Output},
};

use fret_core::{ChangeSource, EventKind, UiAction, UiTree, layout::Length};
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
fn check_fix_applies_parser_loader_and_selector_edits_in_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("main.fret");
    let original = r#"@fret(1)
import "high-contrast.fret" as ui
import "detail.fret" as ui
enum Variant { Solid, Ghost }
@style-facts { variant: Variant }
style (.panel[variant=solid]) { opacity: 0.7 }
template Widget {
    event open_change()
    box;
}
template Main {
    col {
        Widget() &widget { on open-change => {} }
        box { class: "panel"; @fact(variant, Solid) }
    }
}
"#;
    for file in ["high_contrast.fret", "detail.fret"] {
        std::fs::write(
            dir.path().join(file),
            "@fret(1)\nexport template Detail { box; }\n",
        )
        .unwrap();
    }
    std::fs::write(&source, original).unwrap();
    let output = Command::new(FRET)
        .current_dir(dir.path())
        .args(["check", "main.fret", "--fix", "--format", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let fixed = std::fs::read_to_string(source).unwrap();
    for fragment in [
        "\"high_contrast.fret\" as ui",
        "\"detail.fret\" as detail",
        "[variant=Solid]",
        "Widget &widget()",
        "on open_change",
    ] {
        assert!(fixed.contains(fragment), "{fragment}: {fixed}");
    }
}

#[test]
fn check_sandbox_reports_capabilities_and_top_module_contributions() {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in [
        (
            "main.fret",
            r#"@fret(1)
import "panel.fret"
template Main { col { Panel; host_slot { key: "foreign" }; box { width: 32px; height: 32px; backdrop-blur: 4px } } }
"#,
        ),
        (
            "panel.fret",
            r#"@fret(1)
export style (.panel) { backdrop-blur: 8px }
export template Panel { box { class: "panel"; width: 32px; height: 32px } }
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
        let message = issue["message"].as_str().unwrap();
        assert!(
            message.contains("main.fret") && message.contains("panel.fret"),
            "{issue}"
        );
        assert_eq!(issue["related_spans"].as_array().unwrap().len(), 2);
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
    let toggle = schema["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tag| tag["name"] == "toggle")
        .unwrap();
    let trigger = &toggle["parts"][0];
    assert_eq!(trigger["name"], "trigger");
    assert_eq!(trigger["min_count"], 1);
    assert_eq!(trigger["max_count"], 1);
    assert_eq!(toggle["focus_owner"], "trigger");
    assert_eq!(toggle.get("active_descendant_target"), Some(&Value::Null));
    assert_eq!(toggle["keyed_parts"], serde_json::json!([]));
    assert_eq!(toggle["parked_input_keepalive"].as_bool(), Some(false));
    assert_eq!(toggle["visual_outputs"][0], "data-state");
    for (name, kind, part, role, pseudo, attr) in [
        (
            "toggle",
            "bool",
            "trigger",
            "button",
            "checked",
            "data-state",
        ),
        ("tabs", "value", "tab", "tab", "selected", "data-active"),
        (
            "drag_number",
            "number",
            "input",
            "spin-button",
            "invalid",
            "data-scrubbing",
        ),
    ] {
        let tag = schema["tags"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tag| tag["name"] == name)
            .unwrap();
        assert_eq!(tag["ports"][0]["name"], "value");
        assert_eq!(tag["ports"][0]["kind"], kind);
        assert_eq!(tag["ports"][0]["request_action"], "change");
        assert_eq!(tag["ports"][1]["name"], "change");
        assert_eq!(tag["ports"][1]["kind"], "action");
        assert_eq!(tag["focus_owner"], part);
        if name == "tabs" {
            assert_eq!(
                tag["keyed_parts"],
                serde_json::json!(["tab", "panel", "close", "dirty-indicator"])
            );
            assert_eq!(tag["parked_input_keepalive"].as_bool(), Some(true));
        }
        let projection = tag["projections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|projection| projection["part"] == part)
            .unwrap();
        assert_eq!(projection["role"], role);
        assert!(
            projection["pseudo_states"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == pseudo)
        );
        assert!(
            projection["state_attrs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == attr)
        );
    }

    let generated = run(&["bindgen", fixture]);
    assert!(success(&generated).contains("pub const RELAY"));
    assert!(success(&generated).contains("pub const REQUEST_RELAY"));

    let duplicate = include_str!("../fixtures/base_controls.fret").replace(
        "text @part(trigger)",
        "box @part(trigger); text @part(trigger)",
    );
    let options = fret_bindgen::Options {
        custom_tags: fret_base::CONTROL_TAGS.to_vec(),
        ..Default::default()
    };
    let error =
        fret_bindgen::generate(&parse_blueprint(&duplicate).unwrap(), &options).unwrap_err();
    let fret_bindgen::Error::Blueprint(error) = error else {
        panic!("expected a control attachment error: {error}");
    };
    assert!(matches!(
        error.control_attachment().unwrap().kind,
        fret_base::ControlAttachErrorKind::Duplicate {
            maximum: 1,
            actual: 2
        }
    ));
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
    assert_eq!(
        named("general_props", "background")["aliases"],
        serde_json::json!(["bg"])
    );
    for property in ["font", "font-src", "image", "src"] {
        assert_eq!(named("general_props", property)["kind"], "asset");
    }
    for (pattern, kind) in [
        ("class:*", "bool"),
        ("cue-*", "asset"),
        ("material-param.float.*", "scalar"),
        ("material-param.vec4.*", "Vec4"),
    ] {
        assert_eq!(named("patterned_props", pattern)["kind"], kind);
    }
    assert!(
        schema["patterned_props"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["name"] != "on-*")
    );
    assert!(
        named("general_props", "pointer-filter")["enum_values"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "ignore-tree")
    );
    for tag in ["data_table", "data_grid", "icon", "slider"] {
        named("tags", tag);
    }
    let text_input = named("tags", "text_input");
    assert_eq!(text_input["aliases"], serde_json::json!([]));
    let text_value = text_input["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|property| property["name"] == "value")
        .unwrap();
    assert_eq!(text_value["aliases"], serde_json::json!(["text", "label"]));
    let thumb = named("tags", "slider")["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["name"] == "thumb")
        .unwrap();
    assert_eq!(thumb["min_count"], 1);
    assert!(thumb["placement"].is_string());
    let panel = named("templates", "Panel");
    assert_eq!(panel["source_uri"], "valid.fret");
    assert_eq!(panel["exported"], true);
    assert_eq!(panel["params"][0]["type"], "String");
    assert_eq!(panel["params"][0]["default"]["value"], "Open");
    assert_eq!(panel["slots"][0], "body");
    assert_eq!(named("tokens", "$primary")["themes"][0], "brand");
    assert_eq!(
        schema["styles"][0]["selector"],
        ".panel[variant=\"outline\"]"
    );
    assert_eq!(schema["styles"][0]["variants"][0]["name"], "variant");
    assert_eq!(schema["styles"][0]["recipe"][0]["property"], "bg");
    named("actions", "panel.open");
    for asset in [
        "panel-open.ogg",
        "ui.ttf",
        "body.otf",
        "mark.png",
        "panel.png",
    ] {
        assert!(
            schema["assets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["uri"] == asset)
        );
    }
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
    assert_eq!(
        property("text-box-trim")["enum_values"],
        serde_json::json!(["auto", "none", "cap-alphabetic", "cap-baseline"])
    );
    assert_eq!(
        property("font-variant-numeric")["enum_values"],
        serde_json::json!(["normal", "tabular"])
    );
    for (name, kind) in [
        ("font-features", "text"),
        ("font-style", "text"),
        ("font-variations", "text"),
        ("text-decoration", "text"),
        ("text-decoration-color", "color"),
        ("text-decoration-thickness", "scalar"),
        ("text-shadow-color", "color"),
        ("text-shadow-offset-x", "scalar"),
        ("text-shadow-offset-y", "scalar"),
        ("text-stroke-color", "color"),
        ("text-stroke-width", "scalar"),
        ("text-underline-offset", "scalar"),
    ] {
        assert_eq!(property(name)["kind"], kind, "{name}");
    }
}

#[test]
fn check_rejects_malformed_typography_values() {
    let output = run(&["check", "check/invalid_typography.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("invalid value for `text` property `text-box-trim`"),
        "{error}"
    );
    for name in [
        "font-features",
        "font-style",
        "font-variant-numeric",
        "font-variations",
        "text-decoration",
        "text-decoration-color",
        "text-decoration-thickness",
        "text-shadow-color",
        "text-shadow-offset-x",
        "text-shadow-offset-y",
        "text-stroke-color",
        "text-stroke-width",
        "text-underline-offset",
    ] {
        assert!(
            error.contains(&format!("invalid value for style property `{name}`")),
            "{error}"
        );
    }
    assert!(
        error.contains("invalid_typography.fret:") && error.contains('^'),
        "{error}"
    );
}

#[test]
fn check_validates_quad_decoration_syntax_and_exports_its_schema() {
    let output = run(&[
        "check",
        "check/quad_style.fret",
        "--schema-json",
        "--deny-warnings",
    ]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let props = schema["general_props"].as_array().unwrap();
    let property = |name: &str| props.iter().find(|item| item["name"] == name).unwrap();
    assert_eq!(
        property("background-clip")["enum_values"],
        serde_json::json!(["border-box", "padding-box"])
    );
    assert!(props.iter().all(|item| item["name"] != "rim-color"));
    for (name, kind) in [
        ("box-shadow", "text"),
        ("gradient", "text"),
        ("inset-shadow-color", "color"),
        ("inset-shadow-offset-x", "scalar"),
        ("inset-shadow-offset-y", "scalar"),
        ("inset-shadow-blur", "scalar"),
        ("inset-shadow-spread", "scalar"),
    ] {
        assert_eq!(property(name)["kind"], kind, "{name}");
    }

    let output = run(&["check", "check/invalid_quad_style.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    for name in [
        "box-shadow",
        "gradient",
        "inset-shadow-blur",
        "background-clip",
    ] {
        assert!(
            error.contains(&format!("invalid value for style property `{name}`")),
            "{error}"
        );
    }
    assert_eq!(
        error
            .matches("invalid value for style property `gradient`")
            .count(),
        2,
        "{error}"
    );
    assert!(
        error.contains("invalid value for `box` property `box-shadow`"),
        "{error}"
    );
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
    let general = |name| named(&schema["general_props"], name);
    assert_eq!(general("id")["kind"], "text");
    assert_eq!(general("clip-path")["kind"], "text");
    assert_eq!(
        general("blend-mode")["enum_values"],
        serde_json::json!([
            "src-over", "multiply", "screen", "additive", "darken", "lighten", "subtract", "dst-in"
        ])
    );
    for prop in [
        "skew-x",
        "skew-y",
        "rotate-x",
        "rotate-y",
        "translate-z",
        "perspective",
    ] {
        assert_eq!(general(prop)["kind"], "scalar", "{prop}");
    }
    let tag = |name| named(&schema["tags"], name);
    let slot = named(&tag("render_slot")["properties"], "id");
    assert_eq!(slot["kind"], "Int");
    assert_eq!(slot["required"], true);
    let host_slot = tag("host_slot")["properties"].as_array().unwrap();
    assert!(
        host_slot
            .iter()
            .any(|prop| prop["name"] == "key" && prop["required"] == true)
    );
    assert!(host_slot.iter().all(|prop| prop["name"] != "id"));
    assert_eq!(
        named(&tag("viewport")["properties"], "fit")["enum_values"],
        serde_json::json!(["fill", "contain", "cover"])
    );
    let main = named(&schema["templates"], "Main");
    assert_eq!(main["slots"], serde_json::json!(["overlay"]));
}

#[test]
fn check_rejects_invalid_w2a_compositing_and_slot_values() {
    let output = run(&["check", "check/invalid_w2a_compositing.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    for prop in ["blend-mode", "fit", "clip-path", "translate-z", "rotate-x"] {
        assert!(
            error.contains(&format!("invalid value for style property `{prop}`")),
            "{error}"
        );
    }
    assert!(error.contains("invalid_w2a_compositing.fret:") && error.contains('^'));

    let output = run(&["check", "check/invalid_render_slot.fret"]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("`render-slot`") && error.contains("`id`") && error.contains("u32"),
        "{error}"
    );
    assert!(error.contains("invalid_render_slot.fret:") && error.contains('^'));
}

#[test]
fn shared_validation_reports_utf8_snippets_and_checks_hidden_branches() {
    for (file, expected) in [
        ("missing_part.fret", "thumb"),
        ("hidden_argument.fret", "unknown argument `lable`"),
        (
            "typed_default.fret",
            "value does not match its declared type",
        ),
        (
            "wrong_inline_type.fret",
            "invalid value for `box` property `width`",
        ),
        (
            "wrong_forwarded_type.fret",
            "invalid value for `box` property `width`",
        ),
        (
            "wrong_style_property.fret",
            "unknown style property `algn-items`",
        ),
        (
            "wrong_style_expression.fret",
            "style property `opacity` expects Scalar, got `bool`",
        ),
        (
            "wrong_element_property.fret",
            "unknown property `algn-items`",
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
        error.contains("undefined_token.fret:20:") && error.contains("主题"),
        "{error}"
    );
    for token in ["$missing", "$subtree"] {
        assert!(
            error.contains(&format!("undefined token `{token}`")),
            "{error}"
        );
    }
    for (file, expected) in [
        ("check/missing_part.fret", "thumb"),
        ("check/hidden_argument.fret", "lable"),
    ] {
        for entry in [&[][..], &["--entry", "Main"][..]] {
            let output = run(&[&["bindgen", file], entry].concat());
            assert!(!output.status.success());
            assert!(String::from_utf8(output.stderr).unwrap().contains(expected));
        }
    }
}

#[test]
fn token_checks_follow_each_call_site_and_active_theme() {
    for (file, token, count) in [
        ("call_site_tokens.fret", "$accent", 2),
        ("explicit_light.fret", "$dark-only", 2),
        ("projected_slot_token.fret", "$callee-only", 1),
    ] {
        let output = run(&["check", &format!("check/{file}")]);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "{file} passed: {error}");
        assert_eq!(
            error.matches(&format!("undefined token `{token}`")).count(),
            count,
            "{error}"
        );
        assert_eq!(error.matches("undefined token").count(), count, "{error}");
    }
    success(&run(&[
        "check",
        "check/lexical_scopes.fret",
        "--deny-warnings",
    ]));
    success(&run(&["check", "check/popup_parent_token.fret"]));
}

#[test]
fn style_usage_follows_authored_keys_and_forwarded_selector_attributes() {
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
    let [keyed, forwarded]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let style = tree.style(keyed).unwrap();
    assert_eq!(style.opacity, 0.8);
    assert_eq!(
        style.background,
        fret_render::Color::from_srgb8(0x12, 0x34, 0x56, 0xff)
    );
    assert_eq!(tree.style(forwarded).unwrap().width, Length::Px(32.0));
}

#[test]
fn schema_deduplicates_recipes_by_namespace() {
    let output = run(&["check", "check/schema", "--schema-json"]);
    let schema: Value = serde_json::from_str(success(&output)).unwrap();
    let styles = schema["styles"].as_array().unwrap();
    assert_eq!(styles.len(), 2, "{styles:?}");
    for (style, namespace) in styles.iter().zip(["left", "right"]) {
        assert_eq!(style["namespace"], namespace);
        assert_eq!(style["source_uri"], "shared.fret");
        assert_eq!(
            style["recipe"][0]["entries"][0]["value"]["value"],
            format!("${namespace}::accent")
        );
    }
    let tokens = schema["tokens"].as_array().unwrap();
    assert_eq!(tokens.len(), 2, "{tokens:?}");
    for (token, namespace) in tokens.iter().zip(["left", "right"]) {
        assert_eq!(token["name"], format!("${namespace}::accent"));
        assert_eq!(token["declarations"].as_array().unwrap().len(), 1);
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
    let [defaulted, literal, reactive]: [_; 3] = tree.children(mount.root()).try_into().unwrap();
    for (button, expected) in [(defaulted, 16.0), (literal, 16.0), (reactive, 24.0)] {
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
        assert!(matches!(
            store.drain_actions(&mut tree).as_slice(),
            [UiAction::Trigger { payload: Some(UiValue::F64(value)), .. }] if *value == expected
        ));
    }
    assert!(store.set(size, UiValue::I64(32)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.trigger(reactive, &EventKind::Click, ChangeSource::Mouse));
    assert!(matches!(
        store.drain_actions(&mut tree).as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::F64(32.0)),
            ..
        }]
    ));
}

#[test]
fn directory_validation_detects_cycles_and_promotes_private_style_warnings() {
    let cycle = run(&["check", "cycles"]);
    assert!(!cycle.status.success());
    assert!(
        String::from_utf8(cycle.stderr)
            .unwrap()
            .contains("import cycle")
    );
    let args = ["check", "check/unused_style.fret"];
    let output = run(&args);
    success(&output);
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        diagnostic.matches("unused file-private style").count(),
        1,
        "{diagnostic}"
    );
    assert!(diagnostic.contains(".misspelled"));
    assert!(
        !run(&[&args[..], &["--deny-warnings"]].concat())
            .status
            .success()
    );
}

#[test]
fn builtin_library_indexes_use_the_manifest_palette_catalog() {
    for (package, template) in [("app", "Button"), ("studio", "ToolStrip")] {
        let input = format!("@fret-ui/{package}/index.fret");
        success(&run(&["check", &input, "--builtin", "--format", "json"]));

        let entry = run(&["check", &input, "--builtin", "--entry", template]);
        let errors = String::from_utf8(entry.stderr).unwrap();
        assert!(
            !entry.status.success() && errors.contains("undefined token"),
            "{input}: {errors}"
        );
    }
}

#[test]
fn standalone_package_checks_catalog_public_roles_and_respect_authored_palettes() {
    let dir = tempfile::tempdir().unwrap();
    let package = format!("@sample/widgets={}", dir.path().display());
    let dependency_dir = dir.path().join("dependency");
    let dependency = format!("@sample/dependency={}", dependency_dir.display());
    let index = dir.path().join("index.fret");
    let templates = "export template Panel { box { opacity: $(ink.opacity) } }\n";
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    std::fs::create_dir(&dependency_dir).unwrap();
    std::fs::write(
        dependency_dir.join("index.fret"),
        format!("@fret(1)\n{templates}"),
    )
    .unwrap();
    std::fs::write(
        themes.join("nord_dark.fret"),
        "@fret(1)\n@tokens { export ink.opacity: Number = 0.6; ink.private: 0.5 }\n",
    )
    .unwrap();
    std::fs::write(
        themes.join("density.fret"),
        "@fret(1)\n@tokens { export ink.secondary: Number = 0.8 }\n",
    )
    .unwrap();
    let check = || {
        Command::new(FRET)
            .current_dir(dir.path())
            .args([
                "check",
                "@sample/widgets/index.fret",
                "--package",
                &package,
                "--package",
                &dependency,
            ])
            .output()
            .unwrap()
    };
    std::fs::write(&index, format!("@fret(1)\n{templates}")).unwrap();
    success(&check());

    let private = templates.replace("ink.opacity", "ink.private");
    std::fs::write(&index, format!("@fret(1)\n{private}")).unwrap();
    let output = check();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("undefined token `$ink.private`"));

    std::fs::write(
        &index,
        format!("@fret(1)\nimport \"@sample/dependency/index.fret\" as dep\n{templates}"),
    )
    .unwrap();
    let output = check();
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(
        errors.contains("@sample/dependency/index.fret:")
            && errors.contains("undefined token `$ink.opacity`"),
        "{errors}"
    );

    for (name, expected) in [("nord_dark", true), ("density", false)] {
        std::fs::write(
            &index,
            format!("@fret(1)\nimport \"themes/{name}.fret\"\n{templates}"),
        )
        .unwrap();
        let output = check();
        assert_eq!(
            output.status.success(),
            expected,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn builtin_galleries_use_standard_tags_and_emit_their_reachable_actions() {
    let scenarios: &[(&str, &[&str])] = &[
        (
            "app",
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
            "studio",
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
    for (package, actions) in scenarios {
        let input = format!("@fret-ui/{package}/gallery.fret");
        let bindings = run(&["bindgen", &input, "--builtin", "--entry", "Gallery"]);
        let code = success(&bindings);
        for action in *actions {
            assert!(
                code.contains(&format!("{action:?}")),
                "missing {action} in {package}"
            );
        }
        success(&run(&["check", &input, "--builtin", "--entry", "Gallery"]));
    }
    success(&run(&[
        "check",
        "@fret-ui/icons/index.fret",
        "--builtin",
        "--deny-warnings",
    ]));
}

#[test]
fn cli_resolves_scoped_overlays_and_rejects_unscoped_roots() {
    let root = Path::new(FIXTURES).join("icons_overlay");
    let package = format!("@fret-ui/icons={}", root.display());
    let args = [
        "bindgen",
        "@fret-ui/icons/index.fret",
        "--builtin",
        "--package",
        &package,
    ];
    let output = run(&args);
    assert!(success(&output).contains("OVERLAY_ACTIVATE"));
    let conflict = run(&[&args[..], &["--package", "@fret-ui=."]].concat());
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
    assert!(authored.contains("theme brand {\n    @tokens {"));
    assert!(authored.contains("primitive.blue.dtcg-x353030:"));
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
