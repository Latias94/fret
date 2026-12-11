use std::{fs, path::Path, process::Command};

const SOURCE: &str = r#"@fret(1)

import { NumberField } from "@fret_ui/app/components/field.fret"
import { TreeOutlinerRow } from "@fret_ui/studio/components/tree_outliner.fret"

export component Main() {
    col() {
        NumberField(label: t("zoom-level"))
        TreeOutlinerRow(item: { id: 1u64, label: t("scene-root") })
    }
}
"#;

const CATALOG: &str = r#"
zoom-level = Zoom level
scene-root = Scene root
"#;

#[test]
fn checks_localized_components_through_disk_and_builtin_official_exports() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    let source = dir.path().join("src/official.fret");
    let catalog = dir.path().join("en.ftl");
    fs::write(&source, SOURCE).unwrap();
    fs::write(&catalog, CATALOG).unwrap();

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let disk = [
        "--package",
        "@fret_ui/app=registries/fret-ui-app",
        "--package",
        "@fret_ui/studio=registries/fret-ui-studio",
        "--package",
        "@fret_ui/icons=registries/fret-ui-icons",
    ];
    for packages in [&disk[..], &["--builtin"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_fret"))
            .current_dir(&repo)
            .arg("l10n")
            .arg(&source)
            .arg(&catalog)
            .args(packages)
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{packages:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fs::write(&catalog, "zoom-level = Zoom level\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(&repo)
        .arg("l10n")
        .arg(&source)
        .arg(&catalog)
        .arg("--builtin")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    assert!(
        diagnostics.contains("official.fret:9:50: missing key `scene-root`"),
        "{diagnostics}"
    );
}
