use std::{
    fs::{self, File},
    path::Path,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bindgen");
const GENERATED: &str = include_str!("../fixtures/bindgen/hud.rs.txt");

#[test]
fn cli_output_matches_generated_fixture() {
    let source = Path::new(FIXTURES).join("hud.fret");
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .args([
            "bindgen",
            "--module",
            "bindings",
            "--path-type",
            "player.level=crate::Level",
            "--path-type",
            "player.score=::core::primitive::i32",
            "--path-type",
            "hud.zoom=::core::primitive::f32",
            "--action-name",
            "hud.cast=cast_spell",
        ])
        .arg(source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, GENERATED.replace("\r\n", "\n").as_bytes());
}

#[test]
fn cli_bindgen_output_keeps_the_existing_mtime_when_bytes_match() {
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("nested/bindings.rs");
    let source = directory.path().join("feature.fret");
    let run = |flag| {
        let result = Command::new(env!("CARGO_BIN_EXE_fret"))
            .args(["bindgen", "--entry", "Feature"])
            .arg(&source)
            .arg(flag)
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(result.stdout.is_empty());
    };
    let document = "@fret(1)\n\naction save() = \"save\"\nexport component Feature() {\n    row(w: 100px, role: .button, a11y_label: \"Save\") {\n        on press => emit save()\n    }\n}\n";
    fs::write(&source, document).unwrap();
    run("-o");
    let original = fs::read(&output).unwrap();
    let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::options()
        .write(true)
        .open(&output)
        .unwrap()
        .set_modified(time)
        .unwrap();
    fs::write(&source, document.replace("w: 100px", "w: 120px")).unwrap();
    run("--output");
    assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), time);
    assert_eq!(fs::read(&output).unwrap(), original);
    fs::write(&source, document.replace("= \"save\"", "= \"apply\"")).unwrap();
    run("-o");
    assert_ne!(fs::read(&output).unwrap(), original);
    assert_ne!(fs::metadata(&output).unwrap().modified().unwrap(), time);
}

#[test]
fn cli_resolves_declared_package_dependencies_for_the_selected_entry() {
    let fixtures = Path::new(FIXTURES);
    let root = fixtures.join("project");
    let run = |entry: &str| {
        Command::new(env!("CARGO_BIN_EXE_fret"))
            .args(["bindgen", "--root"])
            .arg(&root)
            .args(["src/main.fret", "--entry", entry, "--module", "project_ui"])
            .output()
            .unwrap()
    };

    let output = run("Main");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = String::from_utf8(output.stdout).unwrap();
    assert!(code.contains("pub mod project_ui {"));
    for source_name in ["Main", "host.message"] {
        assert!(
            code.contains(&format!("{source_name:?}")),
            "missing {source_name}"
        );
    }
    assert!(!code.contains("\"Other\""), "{code}");
    let unknown = run("Missing");
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown template `Missing`"));
}
