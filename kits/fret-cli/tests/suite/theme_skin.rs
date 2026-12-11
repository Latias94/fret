use std::{fs, path::Path, process::Command};

use serde_json::Value;

fn fret(dir: &Path, args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{args:?}: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn token_is(value: &Value, path: &str) -> bool {
    value.as_str().is_some_and(|name| name.ends_with(path))
}

#[test]
fn independent_brand_passes_tokens_and_skin_checks() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let base = "app";
    let theme = format!("{base}/north.fret");
    let skin = format!("{base}/north.skin.fret");
    let args = [
        "theme",
        "init",
        "--out",
        &theme,
        "--name",
        "North",
        "--base",
        base,
        "--with-skin",
        "--json",
    ];
    let generated = fret(dir, &args, true);
    assert_eq!(generated["base"], base);
    assert_eq!(generated["name"], "North");
    assert_eq!(generated["status"], "passed");
    let theme_source = fs::read_to_string(dir.join(&theme)).unwrap();
    let skin_source = fs::read_to_string(dir.join(&skin)).unwrap();
    assert!(theme_source.starts_with("@fret(1)\n"));
    let trigger = "as export part trigger: Skin<Paint, Typography>";
    assert!(skin_source.contains(trigger));
    assert!(!skin_source.contains("@fret_ui/"));

    for optional in [&[][..], &["--apca"][..]] {
        let mut args = vec!["tokens", "check", &theme, "--json"];
        args.extend_from_slice(optional);
        let checked = fret(dir, &args, true);
        assert_eq!(checked["status"], "passed");
        let pairs = checked["pairs"].as_array().unwrap();
        for mode in ["light", "dark", "high-contrast"] {
            let pair = pairs
                .iter()
                .find(|pair| {
                    pair["theme"] == mode && token_is(&pair["foreground"], "text.on_accent")
                })
                .unwrap();
            assert!(pair["cr"].as_f64().unwrap() >= 4.5, "{pair}");
            if !optional.is_empty() {
                assert!(pair["lc"].as_f64().unwrap().abs() >= 60.0, "{pair}");
            }
        }
    }

    let checked = fret(
        dir,
        &["skin", "check", &skin, "--suite=l1-l2", "--json"],
        true,
    );
    assert_eq!(checked["l1"]["status"], "passed");
    assert_eq!(checked["l2"]["status"], "passed");
    let entries = checked["l2"]["entries"].as_object().unwrap();
    assert!(entries.len() >= 2, "{checked}");
    let mut disabled = 0;
    for entry in entries.values() {
        assert_eq!(entry["phases"]["layout"], "passed", "{entry}");
        assert_eq!(entry["phases"]["semantics"], "passed", "{entry}");
        assert_eq!(entry["phases"]["pixels"], "limited", "{entry}");
        let interaction = &entry["interaction"];
        assert!(
            interaction["keyboard_targets"].as_u64().unwrap() > 0,
            "{entry}"
        );
        assert!(
            interaction["pointer_targets"].as_u64().unwrap() > 0,
            "{entry}"
        );
        assert!(
            interaction["accesskit_updates"].as_u64().unwrap() > 1,
            "{entry}"
        );
        disabled += interaction["disabled_targets"].as_u64().unwrap();
    }
    assert!(disabled > 0);
    assert_eq!(
        entries["BrandToggle"]["interaction"]["keyboard_activations"],
        1
    );
    assert_eq!(
        entries["BrandToggle"]["interaction"]["pointer_activations"],
        1
    );

    let backup = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(!backup.status.success());
    assert_eq!(fs::read_to_string(dir.join(&theme)).unwrap(), theme_source);
    assert_eq!(fs::read_to_string(dir.join(&skin)).unwrap(), skin_source);
    let mut force = args.to_vec();
    force.push("--force");
    fret(dir, &force, true);
    assert_eq!(fs::read_to_string(dir.join(&theme)).unwrap(), theme_source);
    assert_eq!(fs::read_to_string(dir.join(&skin)).unwrap(), skin_source);

    fs::remove_file(dir.join(&theme)).unwrap();
    let blocked = fret(dir, &args, false);
    assert_eq!(blocked["status"], "failed");
    assert!(!dir.join(&theme).exists());
    assert_eq!(fs::read_to_string(dir.join(&skin)).unwrap(), skin_source);
    fret(dir, &force, true);

    let mut broken_source = skin_source;
    let toggle = broken_source.find("export component BrandToggle").unwrap();
    let part = toggle + broken_source[toggle..].find(trigger).unwrap();
    broken_source.replace_range(part..part + trigger.len(), "");
    fs::write(dir.join(&skin), broken_source).unwrap();
    let broken = fret(
        dir,
        &["skin", "check", &skin, "--suite=l1-l2", "--json"],
        false,
    );
    assert_eq!(broken["l1"]["status"], "failed", "{broken}");
    assert_eq!(broken["l2"]["status"], "skipped", "{broken}");
    assert!(
        broken["l1"]["diagnostics"].to_string().contains("trigger"),
        "{broken}"
    );
}

#[test]
fn studio_scaffold_extends_the_public_schema_and_its_named_themes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let theme = "src/north.fret";
    let companion = "src/north.skin.fret";
    let generated = fret(
        dir,
        &[
            "theme",
            "init",
            "--out",
            theme,
            "--base",
            "studio",
            "--with-skin",
            "--json",
        ],
        true,
    );
    assert_eq!(generated["status"], "passed");
    let source = fs::read_to_string(dir.join(theme)).unwrap();
    for mode in ["light", "dark", "high_contrast"] {
        assert!(source.contains(&format!(
            "theme {mode} for StudioTokens extends studio_{mode}"
        )));
    }
    fs::write(
        dir.join("fret.toml"),
        "[package]\nname = 'studio-preview'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/north.skin.fret'\n\
         [dependencies]\n'@fret_ui/studio' = '1.0.0'\n",
    )
    .unwrap();
    fret(
        dir,
        &["check", companion, "--builtin", "--format=json"],
        true,
    );

    // The imported schema's defaults have their own contrast findings.
    let report = fret(
        dir,
        &["tokens", "check", theme, "--builtin", "--apca", "--json"],
        false,
    );
    let pairs = report["pairs"].as_array().unwrap();
    assert!(pairs.iter().any(|pair| pair["theme"] == "base"
        && pair["foreground_source"]["uri"] == "@fret_ui/studio/src/themes/dark.fret"));
    for mode in ["light", "dark", "high-contrast"] {
        let pairs = pairs
            .iter()
            .filter(|pair| pair["theme"] == mode)
            .collect::<Vec<_>>();
        assert!(!pairs.is_empty(), "{mode}: {report}");
        for pair in pairs {
            assert_eq!(pair["status"], "passed", "{pair}");
        }
    }
}

#[test]
fn skin_suite_mounts_a_reexported_component_with_defaults_through_an_entry() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("controls.fret"),
        r#"@fret(1)
export component Caption(label: String = "Default caption") {
    text(label)
}
"#,
    )
    .unwrap();
    let entry = r#"@fret(1)
export import "./controls.fret" as brand

export component CaptionPreview() {
    brand::Caption()
}
"#;
    fs::write(dir.join("skin.fret"), entry).unwrap();
    let report = fret(
        dir,
        &["skin", "check", "skin.fret", "--suite", "l1-l2", "--json"],
        true,
    );
    assert_eq!(report["l2"]["status"], "passed", "{report}");
    assert!(
        report["l2"]["entries"]["CaptionPreview"]["semantics"]
            .to_string()
            .contains("Default caption"),
        "{report}"
    );
    assert_eq!(fs::read_to_string(dir.join("skin.fret")).unwrap(), entry);
}

#[test]
fn low_contrast_override_reports_exact_pair_and_source_sites() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fret(
        dir,
        &["theme", "init", "--out", "north.fret", "--json"],
        true,
    );
    let overlay = r#"@fret(1)
import { BrandTokens } from "./north.fret"
export theme light for BrandTokens {
    text {
        primary = $BrandTokens.surface.base
    }
}
"#;
    fs::write(dir.join("low.fret"), overlay).unwrap();
    let report = fret(
        dir,
        &["tokens", "check", "low.fret", "--apca", "--json"],
        false,
    );
    assert_eq!(report["status"], "failed");
    let mut pairs = report["pairs"].as_array().unwrap().iter().filter(|pair| {
        pair["theme"] == "light"
            && token_is(&pair["foreground"], "text.primary")
            && token_is(&pair["background"], "surface.base")
    });
    let pair = pairs.next().unwrap();
    assert!(pairs.next().is_none(), "{report}");
    assert_eq!(pair["status"], "failed", "{pair}");
    assert_eq!(pair["cr"].as_f64(), Some(1.0), "{pair}");
    assert_eq!(pair["lc"].as_f64(), Some(0.0), "{pair}");
    let at = &pair["foreground_source"];
    let start = at["span"]["start"].as_u64().unwrap() as usize;
    let end = at["span"]["end"].as_u64().unwrap() as usize;
    assert_eq!(at["uri"], "low.fret");
    assert_eq!(&overlay[start..end], "$BrandTokens.surface.base");
    assert_eq!(pair["background_source"]["uri"], "north.fret");
    assert_eq!(pair["foreground_source"]["line"], 5);
}

#[test]
fn tokens_check_composites_colors_and_enforces_the_selected_thresholds() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let theme = r#"@fret(1)
export tokens TestTokens {
    surface {
        base: Color = linear_rgba(1.0, 1.0, 1.0, 1.0)
        raised: Color = #00000033
    }
    text {
        primary: Color = $TestTokens.brand.ink
    }
    brand {
        ink: Color = with_alpha(oklch(0.0, 0.0, 0deg), 0.9)
    }
    border {
        focus: Color = #767676
    }
}
"#;
    fs::write(dir.join("theme.fret"), theme).unwrap();
    let check = |args: &[&str], success| {
        let mut command = vec!["tokens", "check", "theme.fret", "--json"];
        command.extend_from_slice(args);
        fret(dir, &command, success)
    };
    let report = check(&[], true);
    let pairs = report["pairs"].as_array().unwrap();
    let pair = pairs
        .iter()
        .find(|pair| {
            token_is(&pair["foreground"], "text.primary")
                && token_is(&pair["background"], "surface.raised")
        })
        .unwrap();
    let cr = pair["cr"].as_f64().unwrap();
    assert!((cr - 0.85 / 0.13).abs() < 1e-5, "{pair}");
    assert!(pair.get("lc").is_none(), "{pair}");

    let report = check(&["--apca-threshold", "100"], false);
    let failed = report["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pair| pair["status"] == "failed")
        .unwrap();
    assert!(token_is(&failed["foreground"], "text.primary"), "{failed}");
    assert!(failed["cr"].as_f64().unwrap() > 4.5, "{failed}");
    assert!(failed["lc"].as_f64().unwrap().abs() < 100.0, "{failed}");
    assert_eq!(failed["min_lc"], 100.0);

    let high_contrast = r#"
export theme high_contrast for TestTokens {
    text {
        primary = #767676
    }
}
"#;
    fs::write(dir.join("theme.fret"), format!("{theme}{high_contrast}")).unwrap();
    let report = check(&[], false);
    let failed = report["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pair| pair["status"] == "failed")
        .unwrap();
    assert_eq!(failed["theme"], "high-contrast");
    assert_eq!(failed["min_cr"], 7.0);
    assert!(failed["cr"].as_f64().unwrap() < 7.0, "{failed}");
}

#[test]
fn skin_suite_distinguishes_static_runtime_and_fixture_limits() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = |text| fs::write(dir.join("skin.fret"), text).unwrap();
    let check = |success| {
        fret(
            dir,
            &["skin", "check", "skin.fret", "--suite", "l1-l2", "--json"],
            success,
        )
    };

    source(
        r#"@fret(1)
extern readonly checked: Bool = "fixture.checked"
export component Sample() wraps headless::Toggle {
    row(value <=> checked, w: 80px, h: 24px, a11y_label: "Toggle") as part trigger {
        text("Toggle")
    }
}
"#,
    );
    let report = check(false);
    assert_eq!(report["l1"]["status"], "failed");
    assert_eq!(report["l2"]["status"], "skipped");
    assert!(
        report["l1"]["diagnostics"].to_string().contains("checked"),
        "{report}"
    );

    source(
        r#"@fret(1)
export component Sample() {
    frame(w: 80px, h: 24px, role: "buton") {}
}
"#,
    );
    let report = check(false);
    assert_eq!(report["l1"]["status"], "failed");
    assert_eq!(report["l2"]["status"], "skipped");

    source(
        r#"@fret(1)
export component Sample() {
    text_input(w: 80px, h: 24px)
}
"#,
    );
    let report = check(false);
    assert_eq!(report["l1"]["status"], "passed");
    assert_eq!(
        report["l2"]["entries"]["Sample"]["phases"]["semantics"],
        "failed"
    );
    assert!(
        report["l2"]["entries"]["Sample"]["issues"]
            .to_string()
            .contains("missing_accessible_name"),
        "{report}"
    );

    source(
        r#"@fret(1)
export component Sample(caption: String) {
    text(caption)
}
"#,
    );
    let report = check(true);
    assert_eq!(report["l1"]["status"], "passed");
    assert_eq!(report["l2"]["status"], "limited");
    assert_eq!(
        report["l2"]["entries"]["Sample"]["coverage"][0]["resource"],
        "caption"
    );
}
