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
        ("tabs", "string", "tab", "tab", "selected", "data-active"),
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

    let duplicate = include_str!("fixtures/base_controls.fret").replace(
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
        ("material-param.vec4.*", "vec4"),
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
    assert_eq!(text_input["aliases"], serde_json::json!(["text-input"]));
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
    let slot = named(&tag("render-slot")["properties"], "id");
    assert_eq!(slot["kind"], "i64");
    assert_eq!(slot["required"], true);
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
        parse_blueprint(include_str!("fixtures/check/selector_forwarding.fret")).unwrap();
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
        parse_blueprint(include_str!("fixtures/check/typed_float_params.fret")).unwrap();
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
fn cli_resolves_scoped_overlays_and_rejects_overlapping_roots() {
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
            .contains("overlaps")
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
