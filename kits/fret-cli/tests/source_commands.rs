use std::{fs, path::Path, process::Command};

use fret_tooling::{
    DocumentIndex, Severity,
    catalog::{TagScope, standard_descriptor_catalog},
    source_diagnostics,
};
use serde_json::{Value, json};

const NAMING_SOURCE: &str = "@fret(1)\nexport enum Direction { Self, Other }\naction choose(Direction)\ntemplate UIButton { let value = 0; box }\n";

fn fret(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn builtin_docs_show_the_canonical_story_source() {
    let docs = fret(&["docs", "number_field"]);
    assert!(docs.contains("@fret-ui/stories/app/workspace.fret"));
    let provider = fret_ui_assets::BuiltinAssetProvider::new();
    let catalog = fret_tooling::stories::StoryCatalog::discover(provider.story_sources()).unwrap();
    let story = catalog.get("app.workspace").unwrap();
    let snippet = docs
        .split_once("```fret\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    assert!(snippet.contains("NumberField(") || snippet.contains("NumberField &"));
    assert!(story.source.contains(snippet));
    let unknown = Command::new(env!("CARGO_BIN_EXE_fret"))
        .args(["docs", "missing::NumberField"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
}

#[test]
fn disk_and_package_entries_have_the_same_identity() {
    for (command, tail) in [
        ("bindgen", &["--entry", "Gallery"][..]),
        ("check", &["--entry", "Gallery", "--schema-json"][..]),
        ("tokens", &["fret-to-dtcg"][..]),
    ] {
        let mut args = vec![command];
        let file = match command {
            "tokens" => {
                args.extend(tail);
                "themes/dark.fret"
            }
            _ => "gallery.fret",
        };
        args.extend([
            "--root",
            ".",
            "--package",
            "@fret-ui/app=registries/fret-ui-app",
            "--builtin",
        ]);
        let disk = format!("registries/fret-ui-app/{file}");
        let package = format!("@fret-ui/app/{file}");
        let run = |entry| {
            let mut args = args.clone();
            args.push(entry);
            if command != "tokens" {
                args.extend(tail);
            }
            fret(&args)
        };
        let output = run(&disk);
        assert!(!output.is_empty());
        assert_eq!(output, run(&package), "{command}");
    }
}

#[test]
fn checks_official_registry_directories_with_their_palette_contract() {
    for registry in ["registries/fret-ui-app", "registries/fret-ui-studio"] {
        let output = fret(&["check", registry, "--builtin", "--format=json"]);
        let mut diagnostics: Vec<Value> = serde_json::from_str(&output).unwrap();
        // TODO(wave-4-cutover): Remove this filter when the published sources migrate.
        diagnostics.retain(|item| !legacy_registry_naming_warning(item));
        assert!(
            diagnostics.is_empty(),
            "{registry}: expected zero static diagnostics, got {diagnostics:?}"
        );
    }
}

fn legacy_registry_naming_warning(item: &Value) -> bool {
    let (start, name, message) = match (item["uri"].as_str(), item["code"].as_str()) {
        (
            Some(
                "@fret-ui/app/themes/high-contrast.fret"
                | "@fret-ui/studio/themes/high-contrast.fret",
            ),
            Some("non_snake_module_filename"),
        ) => (
            0,
            "",
            "Module filename `high-contrast.fret` should be snake_case.",
        ),
        (Some("@fret-ui/studio/components/asset_grid.fret"), Some("rust_keyword_collision")) => {
            let source =
                include_str!("../../../registries/fret-ui-studio/components/asset_grid.fret");
            (
                source.find("param virtual:").unwrap() + "param ".len(),
                "virtual",
                "`virtual` collides with a Rust 2024 keyword.",
            )
        }
        (Some("@fret-ui/studio/components/workbench_inspector.fret"), Some("unused_binding")) => {
            let source = include_str!(
                "../../../registries/fret-ui-studio/components/workbench_inspector.fret"
            );
            (
                source.find("Same(value) => \"\"").unwrap() + "Same(".len(),
                "value",
                "Unused binding `value`.",
            )
        }
        _ => return false,
    };
    item["severity"] == "warning"
        && item["span"] == json!({"start": start, "end": start + name.len()})
        && item["message"]
            .as_str()
            .is_some_and(|text| text.starts_with(message))
}

fn check(root: &Path, args: &[&str]) -> (i32, Vec<Value>) {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(["check", "--root", ".", "--format=json"])
        .args(args)
        .output()
        .unwrap();
    let diagnostics = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{args:?}: {error}: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().unwrap(), diagnostics)
}

#[test]
fn check_publishes_the_five_machine_fixes_and_rechecks_the_result() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
template Main {
    let unused = 2
    state selected: List<String> = []
    row {
        select {
            button @part(trigger) { label: "Choose" }
            scroll_view @part(content) { height: 120px }
        }
        split_pane { box @part(first); box @part(second); box @part(handle) }
        icon { path: "M0 0 H10"; mirror-rtl: true; rotation: $(locale.dir) == "rtl" ? 180deg : 0deg }
        checkbox_group { value <=> selected; text("One") @part(item) { item-key: 1 } }
    }
}
"#;
    fs::write(&path, source).unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret"]);
    assert_eq!(status, 1, "{diagnostics:?}");
    assert!(diagnostics.iter().any(|item| {
        item["severity"] == "error"
            && item["message"]
                .as_str()
                .is_some_and(|text| text.contains("`item-key`"))
    }));
    for code in [
        "unused_binding",
        "W105_FIXED_POPUP_SCROLL_HEIGHT",
        "W114_SPLITTER_MISSING_RESIZE_CURSOR",
        "W120_DUPLICATE_RTL_ICON_FLIP",
        "W116_KEYED_PART_VALUE_TYPE_MISMATCH",
    ] {
        let item = diagnostics
            .iter()
            .find(|item| item["code"] == code)
            .unwrap_or_else(|| panic!("{code}: {diagnostics:?}"));
        assert_eq!(item["applicability"], "machine_applicable", "{item}");
    }
    let (status, diagnostics) = check(root.path(), &["main.fret", "--fix", "--deny-warnings"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let fixed = fs::read_to_string(path).unwrap();
    for text in [
        "let _unused",
        "max-height: 120px",
        "cursor: \"ew-resize\"",
        "item-key: \"1\"",
        "mirror-rtl: true",
    ] {
        assert!(fixed.contains(text), "{fixed}");
    }
    assert!(!fixed.contains("rotation:"));
    assert_eq!(
        check(root.path(), &["main.fret", "--deny-warnings"]),
        (0, Vec::new())
    );
}

#[test]
fn check_fix_preserves_lowercase_cases_in_matches_on_function_results() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
enum Status { ready, done }
fn status() -> Status = Status::ready
fn code() -> Int = match (status()) { ready => 1, done => 2 }
template Main { text(f"{code()}") }
"#;
    fs::write(&path, source).unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret", "--fix"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    assert!(diagnostics.iter().all(|item| item["edits"] == json!([])));
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn check_fix_preserves_a_shared_splitter_handle_with_different_axes() {
    let root = tempfile::tempdir().unwrap();
    let handle_path = root.path().join("handle.fret");
    let handle = "@fret(1)\nexport template Grip { box @part(handle) { cursor: \"ew-resize\" } }\n";
    let entry = |panes: &str| {
        format!(
            r#"@fret(1)
import "handle.fret"
template Main {{ row {{ {panes} }} }}
"#
        )
    };
    let pane = |axis| {
        format!(
            r#"split_pane {{ orientation: "{axis}"; box @part(first); box @part(second); Grip }}"#
        )
    };
    let horizontal = pane("horizontal");
    let vertical = pane("vertical");
    fs::write(&handle_path, handle).unwrap();
    let path = root.path().join("main.fret");
    let unchanged = |target| {
        let (status, diagnostics) = check(root.path(), &[target, "--fix"]);
        assert_eq!(status, 0, "{diagnostics:?}");
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0]["uri"], "handle.fret");
        assert_eq!(
            diagnostics[0]["code"],
            "W114_SPLITTER_MISSING_RESIZE_CURSOR"
        );
        assert_eq!(diagnostics[0]["edits"], json!([]));
        assert_eq!(fs::read_to_string(&handle_path).unwrap(), handle);
    };
    fs::write(&path, entry(&format!("{horizontal}; {vertical}"))).unwrap();
    unchanged("main.fret");

    fs::write(&path, entry(&horizontal)).unwrap();
    fs::write(root.path().join("vertical.fret"), entry(&vertical)).unwrap();
    unchanged(".");

    fs::write(&path, entry(&vertical)).unwrap();
    assert_eq!(
        check(root.path(), &[".", "--fix", "--deny-warnings"]),
        (0, Vec::new())
    );
    assert_eq!(
        fs::read_to_string(handle_path).unwrap(),
        handle.replace("ew-resize", "ns-resize")
    );
}

#[test]
fn check_fix_keeps_inline_values_when_another_entry_supplies_fallback_styles() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("library.fret");
    let library = r#"@fret(1)
export template Glyph {
    icon { class: "glyph"; path: "M0 0 H10"; mirror-rtl: true; rotation: $(locale.dir) == "rtl" ? 180deg : 0deg }
}
export template Popup {
    select {
        button @part(trigger) { label: "Choose" }
        scroll_view @part(content) { class: "results"; height: 120px }
    }
}
"#;
    fs::write(&path, library).unwrap();
    let entry = "@fret(1)\nimport \"library.fret\"\ntemplate Main { row { Glyph; Popup } }\n";
    fs::write(root.path().join("plain.fret"), entry).unwrap();
    fs::write(
        root.path().join("styled.fret"),
        format!(
            "{entry}export style (.glyph) {{ direction: \"ltr\"; rotation: 90deg }}\nexport style (.results) {{ height: 90px }}\n"
        ),
    )
    .unwrap();
    let (status, diagnostics) = check(root.path(), &[".", "--fix"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    for code in [
        "W105_FIXED_POPUP_SCROLL_HEIGHT",
        "W120_DUPLICATE_RTL_ICON_FLIP",
    ] {
        let item = diagnostics
            .iter()
            .find(|item| item["code"] == code)
            .unwrap();
        assert_eq!(item["uri"], "library.fret");
        assert_eq!(item["edits"], json!([]));
    }
    assert_eq!(fs::read_to_string(path).unwrap(), library);
}

#[test]
fn check_fix_inserts_a_cursor_and_removes_rotation_at_the_start_of_an_icon() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
template Main {
    icon {rotation: $(locale.dir) == "rtl" ? 180deg : 0deg;
        path: "M0 0 H10"; mirror-rtl: true; role: "separator"; aria-orientation: "vertical"; focusable: true
    }
}
"#;
    fs::write(&path, source).unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    for code in [
        "W114_SPLITTER_MISSING_RESIZE_CURSOR",
        "W120_DUPLICATE_RTL_ICON_FLIP",
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|item| item["code"] == code && item["applicability"] == "machine_applicable"),
            "{diagnostics:?}"
        );
    }

    assert_eq!(
        check(root.path(), &["main.fret", "--fix", "--deny-warnings"]),
        (0, Vec::new())
    );
    let fixed = fs::read_to_string(path).unwrap();
    assert!(fixed.contains("icon { cursor: \"ns-resize\";"), "{fixed}");
    assert!(!fixed.contains("rotation:"), "{fixed}");
}

#[test]
fn check_and_mcp_share_deprecation_warnings_from_imported_sources() {
    use std::{io::Write, process::Stdio};

    let root = tempfile::tempdir().unwrap();
    let shared = "@fret(1)\nexport const old: Int = 1 @deprecated(note: \"Use the new value\")\nexport template View { text(f\"🐈 {old}\") }\n";
    fs::write(root.path().join("shared.fret"), shared).unwrap();
    fs::write(root.path().join("main.fret"), "@fret(1)\nimport \"shared.fret\" as a\nimport \"shared.fret\" as b\ntemplate Main { a::View; b::View }\n").unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret", "--deny-warnings"]);
    assert_eq!(status, 1, "{diagnostics:?}");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let warning = &diagnostics[0];
    let start = shared.find("{old}").unwrap() + 1;
    assert_eq!(warning["uri"], "shared.fret");
    // The compiler's expression span extends through the format string closer.
    assert_eq!(
        warning["span"],
        serde_json::json!({"start": start, "end": start + "old}\"".len()})
    );
    assert_eq!(warning["code"], "W002_DEPRECATED");
    assert_eq!(warning["severity"], "warning");
    assert_eq!(warning["tags"], serde_json::json!(["deprecated"]));
    let mut child = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root.path())
        .args(["mcp", "--workspace", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
                "name":"check", "arguments":{"path":"main.fret", "deny_warnings":true}
            }
        })
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["diagnostics"],
        serde_json::json!(diagnostics),
        "{response}"
    );
}

fn naming_warnings(uri: &str, source: &str) -> Vec<Value> {
    let index = DocumentIndex::new(uri, source);
    source_diagnostics(&index, &standard_descriptor_catalog(), &TagScope::default())
        .into_iter()
        .filter(|item| item.severity == Severity::Warning)
        .map(|item| serde_json::to_value(item.into_diagnostic()).unwrap())
        .collect()
}

#[test]
fn naming_diagnostics_and_exit_codes_match_for_disk_and_package_entries() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("lib/MyModule.fret"), NAMING_SOURCE).unwrap();
    let path = "lib/MyModule.fret";
    let uri = "@audit/lib/MyModule.fret";
    let mount = "@audit/lib=lib";
    let expected = naming_warnings(path, NAMING_SOURCE);
    assert_eq!(
        expected
            .iter()
            .map(|item| item["code"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "non_snake_module_filename",
            "rust_keyword_collision",
            "non_standard_acronym",
            "unused_binding"
        ]
    );
    assert!(expected[1]["message"].as_str().unwrap().contains("`Self`"));
    for (flags, status) in [(&[][..], 0), (&["--deny-warnings"][..], 1)] {
        let (disk_status, disk) = check(root, &[&[path][..], flags].concat());
        let (package_status, package) =
            check(root, &[&[uri, "--package", mount][..], flags].concat());
        assert_eq!((disk_status, package_status), (status, status));
        assert_eq!(disk, expected);
        assert_eq!(package, naming_warnings(uri, NAMING_SOURCE));
        assert_eq!(
            check(root, &[&[path, "--package", mount][..], flags].concat()),
            (status, package)
        );
    }
}

#[test]
fn check_caps_untargeted_package_warnings_but_keeps_errors_and_target_warnings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(
        root.join("entry.fret"),
        "@fret(1)\nimport \"@audit/lib/index.fret\" as library\ntemplate Main { library::Panel }\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/index.fret"),
        "@fret(1)\nexport import \"HotPanel.fret\"\n",
    )
    .unwrap();
    let leaf = root.join("lib/HotPanel.fret");
    fs::write(&leaf, "@fret(1)\nexport template Panel { box }\n").unwrap();
    let run = |entry| {
        check(
            root,
            &[entry, "--package", "@audit/lib=lib", "--deny-warnings"],
        )
    };
    assert_eq!(run("entry.fret"), (0, Vec::new()));
    for entry in ["@audit/lib/HotPanel.fret", "@audit/lib/index.fret", "."] {
        let (status, diagnostics) = run(entry);
        assert_eq!(status, 1, "{entry}: {diagnostics:?}");
        assert_eq!(diagnostics.len(), 1, "{entry}: {diagnostics:?}");
        assert_eq!(diagnostics[0]["code"], "non_snake_module_filename");
        assert_eq!(diagnostics[0]["uri"], "@audit/lib/HotPanel.fret");
    }
    fs::write(
        &leaf,
        "@fret(1)\nexport template Panel { box { disabled: #true } }\n",
    )
    .unwrap();
    let (status, diagnostics) = run("entry.fret");
    assert_eq!(status, 1);
    let (status, direct) = run("@audit/lib/HotPanel.fret");
    assert_eq!(status, 1);
    assert!(direct.iter().any(|item| item["severity"] == "warning"));
    assert!(
        diagnostics
            .iter()
            .any(|item| item["code"] == "syntax.invalid-color"
                && item["uri"] == "@audit/lib/HotPanel.fret")
    );
    assert_eq!(
        diagnostics,
        direct
            .into_iter()
            .filter(|item| item["severity"] == "error")
            .collect::<Vec<_>>()
    );
}

#[test]
fn check_keeps_local_naming_warnings_when_imports_or_syntax_fail() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = "MyModule.fret";
    let missing = NAMING_SOURCE.replacen("@fret(1)\n", "@fret(1)\nimport \"missing.fret\"\n", 1);
    let invalid = NAMING_SOURCE.replace("box }", "box { disabled: #true } }");
    for (source, error_match, warning_count) in
        [(missing, "missing.fret", 4), (invalid, "color", 1)]
    {
        fs::write(root.join(path), &source).unwrap();
        let (status, diagnostics) = check(root, &[path]);
        assert_eq!(status, 1);
        assert!(
            diagnostics.iter().any(|item| item["severity"] == "error"
                && item["message"].as_str().unwrap().contains(error_match)),
            "{diagnostics:?}"
        );
        let warnings: Vec<_> = diagnostics
            .into_iter()
            .filter(|item| item["severity"] == "warning")
            .collect();
        assert_eq!(warnings.len(), warning_count, "{warnings:?}");
        assert_eq!(warnings, naming_warnings(path, &source));
    }
}

#[test]
fn exports_all_coexistence_dark_tokens_with_builtin_assets() {
    let body = fret(&[
        "tokens",
        "fret-to-dtcg",
        "registries/coexistence.fret",
        "--theme",
        "dark",
        "--builtin",
    ]);
    let tokens: serde_json::Value = serde_json::from_str(&body).unwrap();
    fn count(value: &serde_json::Value) -> usize {
        if value.get("$value").is_some() {
            return 1;
        }
        value
            .as_object()
            .map_or(0, |group| group.values().map(count).sum())
    }
    let app = tokens["app"].as_object().unwrap();
    let app_theme: usize = app
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "icons" | "select"))
        .map(|(_, group)| count(group))
        .sum();
    assert_eq!(app_theme, 85);
    assert_eq!(app["slider"]["track"]["$value"]["hex"], "#6c6c6c");
    assert!(app["control"]["height-sm"].get("$value").is_some());
    assert!(app["status"]["danger-solid"].get("$value").is_some());
    let studio = tokens["studio"].as_object().unwrap();
    let palette: usize = studio
        .iter()
        .filter(|(name, _)| name.as_str() != "icons")
        .map(|(_, group)| count(group))
        .sum();
    assert_eq!(palette, 81);
    assert_eq!(studio["scrub"]["fill"]["$value"]["hex"], "#272f3b");
    assert_eq!(studio["axis"]["x"]["base"]["$value"]["hex"], "#ef7676");
    assert_eq!(studio["axis"]["x"]["ink"]["$value"]["hex"], "#fe8786");
    let icon_catalog: serde_json::Value = serde_json::from_str(&fret(&[
        "tokens",
        "fret-to-dtcg",
        "@fret-ui/icons/index.fret",
        "--builtin",
    ]))
    .unwrap();
    assert_eq!(icon_catalog["icon"]["check"]["$type"], "string");
    assert_eq!(app["icons"], icon_catalog);
    assert_eq!(studio["icons"], icon_catalog);
    let app_icons = count(&app["icons"]);
    let studio_icons = count(&studio["icons"]);
    assert_eq!(count(&tokens["app"]), app_theme + app_icons);
    assert_eq!(count(&tokens["studio"]), palette + studio_icons);
    assert_eq!(
        count(&tokens),
        app_theme + app_icons + palette + studio_icons
    );
    assert_eq!(
        tokens["studio"]["shadow"]["overlay"]["$value"]["alpha"],
        0.4
    );
    assert_eq!(
        tokens["studio"]["status"]["info-tint"]["$value"]["hex"],
        "#243144"
    );
}
