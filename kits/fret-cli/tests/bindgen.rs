use std::{
    fs::{self, File},
    path::Path,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../fret-bindgen/tests/fixtures"
);
const GENERATED: &str = include_str!("../../fret-bindgen/tests/fixtures/hud.rs");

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
    assert_eq!(output.stdout, GENERATED.as_bytes());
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
    let document = "@fret(1)\n\naction save() @host-action(\"save\")\ntemplate Feature {\n    button {\n        width: 100px\n        on click => emit save()\n    }\n}\n";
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
    fs::write(&source, document.replace("width: 100px", "width: 120px")).unwrap();
    run("--output");
    assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), time);
    assert_eq!(fs::read(&output).unwrap(), original);
    fs::write(
        &source,
        document.replace("host-action(\"save\")", "host-action(\"apply\")"),
    )
    .unwrap();
    run("-o");
    assert_ne!(fs::read(&output).unwrap(), original);
    assert_ne!(fs::metadata(&output).unwrap().modified().unwrap(), time);
}

#[test]
fn cli_maps_root_and_packages_and_generates_only_the_selected_entry() {
    let fixtures = Path::new(FIXTURES);
    let root = fixtures.join("project");
    let mut package = std::ffi::OsString::from("@kit=");
    package.push(fixtures);
    let run = |entry: &str, map_package: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fret"));
        command.args(["bindgen", "--root"]).arg(&root);
        if map_package {
            command.arg("--package").arg(&package);
        }
        command
            .args(["ui/main.fret", "--entry", entry, "--module", "project_ui"])
            .output()
            .unwrap()
    };

    let output = run("Main", true);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = String::from_utf8(output.stdout).unwrap();
    assert!(code.contains("pub mod project_ui {"));
    for source_name in [
        "Main",
        "hud::Hud",
        "hud::night",
        "project",
        "hud_tools",
        "footer",
        "host.message",
        "@kit/project/shared.fret",
        "@kit/hud.fret",
        "@kit/fx/glow.wgsl",
    ] {
        assert!(
            code.contains(&format!("{source_name:?}")),
            "missing {source_name}"
        );
    }
    for source_name in [
        "Other",
        "unrelated.path",
        "unrelated_slot",
        "ui/unrelated.wgsl",
    ] {
        assert!(
            !code.contains(&format!("{source_name:?}")),
            "unexpected {source_name}"
        );
    }

    let missing = run("Main", false);
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr)
            .contains("no directory mapped for package \"@kit\"")
    );
    let unknown = run("Missing", true);
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown template `Missing`"));
}
