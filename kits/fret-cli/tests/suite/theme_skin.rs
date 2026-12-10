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

#[test]
fn independent_brand_passes_tokens_and_skin_checks() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for base in ["app", "studio"] {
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
        assert!(skin_source.contains("@part(trigger)"));
        assert!(!skin_source.contains("@fret-ui/"));

        for optional in [&[][..], &["--apca"][..]] {
            let mut args = vec!["tokens", "check", &theme, "--json"];
            args.extend_from_slice(optional);
            let checked = fret(dir, &args, true);
            assert_eq!(checked["status"], "passed");
            let pairs = checked["pairs"].as_array().unwrap();
            for mode in ["light", "dark", "high-contrast"] {
                let pair = pairs
                    .iter()
                    .find(|pair| pair["theme"] == mode && pair["foreground"] == "text.on-accent")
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

        fs::write(
            dir.join(&skin),
            skin_source.replacen("@part(trigger)", "", 1),
        )
        .unwrap();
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
}

#[test]
fn skin_suite_mounts_reexported_templates_with_defaults() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("controls.fret"),
        r#"@fret(1)
export template Caption {
    param label: String = "Default caption"
    text(label)
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("skin.fret"),
        "@fret(1)\nexport import \"controls.fret\" as brand\n",
    )
    .unwrap();
    let report = fret(
        dir,
        &["skin", "check", "skin.fret", "--suite", "l1-l2", "--json"],
        true,
    );
    assert_eq!(report["l2"]["status"], "passed", "{report}");
    assert!(
        report["l2"]["entries"]["brand::Caption"]["semantics"]
            .to_string()
            .contains("Default caption"),
        "{report}"
    );
    let original = fs::read_to_string(dir.join("skin.fret")).unwrap();
    assert!(!original.contains("FretSkinFixture"));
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
import "north.fret" as north
export theme audit @theme(palette: "light") {
    @tokens {
        override north::text.primary: $(north::surface.base)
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
    let pair = report["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pair| {
            pair["theme"] == "light"
                && pair["foreground"] == "north::text.primary"
                && pair["background"] == "north::surface.base"
        })
        .unwrap();
    assert_eq!(pair["status"], "failed", "{pair}");
    assert_eq!(pair["cr"].as_f64(), Some(1.0), "{pair}");
    assert_eq!(pair["lc"].as_f64(), Some(0.0), "{pair}");
    let at = &pair["foreground_source"];
    let start = at["span"]["start"].as_u64().unwrap() as usize;
    let end = at["span"]["end"].as_u64().unwrap() as usize;
    assert_eq!(at["uri"], "low.fret");
    assert_eq!(&overlay[start..end], "$(north::surface.base)");
    assert_eq!(pair["background_source"]["uri"], "north.fret");
    assert_eq!(pair["foreground_source"]["line"], 5);
}

#[test]
fn tokens_check_composites_colors_and_enforces_the_selected_thresholds() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let theme = r#"@fret(1)
@tokens {
    export surface.base: Color = linear_rgba(1, 1, 1, 1)
    export surface.raised: Color = #00000033
    export text.primary: Color = $(brand.ink)
    brand.ink: oklch(0, 0, 0deg, 0.9)
    export border.focus: Color = #767676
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
        .find(|pair| pair["foreground"] == "text.primary" && pair["background"] == "surface.raised")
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
    assert_eq!(failed["foreground"], "text.primary");
    assert!(failed["cr"].as_f64().unwrap() > 4.5, "{failed}");
    assert!(failed["lc"].as_f64().unwrap().abs() < 100.0, "{failed}");
    assert_eq!(failed["min_lc"], 100.0);

    fs::write(dir.join("theme.fret"), format!("{theme}\nexport theme hc @theme(contrast: true) {{\n    @tokens {{ text.primary: #767676 }}\n}}\n")).unwrap();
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
export template Sample {
    toggle {
        value <=> checked
        box @part(trigger) { width: 80px; height: 24px; aria-label: "Toggle" }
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
export template Sample {
    box { width: 80px; height: 24px; role: "buton" }
}
"#,
    );
    let report = check(false);
    assert_eq!(report["l1"]["status"], "failed");
    assert_eq!(report["l2"]["status"], "skipped");

    source(
        r#"@fret(1)
export template Sample {
    text_input { width: 80px; height: 24px }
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
export template Sample {
    param caption: String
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
