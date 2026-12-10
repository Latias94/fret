use std::{fs, path::Path, process::Command};

const SOURCE: &str = r#"@fret(1)

import "@fret-ui/app/components/field.fret" as app
import "@fret-ui/studio/components/tree_outliner.fret" as studio
"#;

const CATALOG: &str = r#"
fret-ui-app-number-field-decrease = Decrease { $label }
fret-ui-app-number-field-increase = Increase { $label }
fret-ui-studio-tree-outliner-toggle = Expand or collapse
fret-ui-studio-tree-outliner-rename = Object name
"#;

#[test]
fn extracts_official_accessibility_messages_from_registries_and_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("official.fret");
    let catalog = dir.path().join("en.ftl");
    fs::write(&source, SOURCE).unwrap();
    fs::write(&catalog, CATALOG).unwrap();

    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let disk = [
        "--package",
        "@fret-ui/app=registries/fret-ui-app",
        "--package",
        "@fret-ui/studio=registries/fret-ui-studio",
        "--package",
        "@fret-ui/icons=registries/fret-ui-icons",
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
}
