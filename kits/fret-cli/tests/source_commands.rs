use std::{path::Path, process::Command};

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
    for (registry, uri, source, message, known_rules) in [
        (
            "registries/fret-ui-app",
            "@fret-ui/app/components/data_grid.fret",
            include_str!("../../../registries/fret-ui-app/components/data_grid.fret"),
            "this same-tier rule can override `:drag-over` paint (`border-color`)",
            &[
                "export style (.app-data-grid-tile:hover) {",
                "export style (.app-data-grid-tile:selected:hover) {",
            ][..],
        ),
        (
            "registries/fret-ui-studio",
            "@fret-ui/studio/components/outliner_row.fret",
            include_str!("../../../registries/fret-ui-studio/components/outliner_row.fret"),
            "this same-tier rule can override `:focus-visible` paint (`ring-width`, `ring-offset`)",
            &[r#"style (.studio-outliner-row[data-active="true"]) {"#][..],
        ),
    ] {
        let output = fret(&["check", registry, "--builtin", "--format=json"]);
        let diagnostics: Vec<serde_json::Value> = serde_json::from_str(&output).unwrap();
        let mut baseline = known_rules.to_vec();
        for item in diagnostics {
            assert_eq!(item["severity"], "warning", "{registry}: {item}");
            assert_eq!(
                item["code"], "W112_SAME_TIER_STATE_OVERRIDE",
                "{registry}: {item}"
            );
            assert_eq!(item["uri"], uri, "{registry}: {item}");
            assert_eq!(item["message"], message, "{registry}: {item}");
            let start = item["span"]["start"].as_u64().unwrap() as usize;
            let rule = source[start..].lines().next().unwrap();
            let known = baseline
                .iter()
                .position(|&entry| entry == rule)
                .unwrap_or_else(|| panic!("{registry}: unexpected warning at {rule}: {item}"));
            baseline.swap_remove(known);
        }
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
    assert_eq!(app["slider"]["track"]["$value"]["hex"], "#666666");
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
