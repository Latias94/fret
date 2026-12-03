use std::{path::Path, process::Command};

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
