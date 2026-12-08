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
    assert_eq!(palette, 84);
    assert_eq!(studio["scrub"]["fill"]["$value"]["hex"], "#252f3e");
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
