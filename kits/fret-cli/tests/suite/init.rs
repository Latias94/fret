use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fret(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn each_template_creates_a_standalone_project_with_checkable_fret_source() {
    let dir = tempfile::tempdir().unwrap();
    for (template, control) in [
        ("app", "Button("),
        ("studio", "SplitPanel("),
        ("hud", "hold_button"),
    ] {
        let target = format!("nested/{template}");
        assert_success(&fret(
            dir.path(),
            &["init", "--template", template, &target],
        ));
        let target = dir.path().join(target);

        let manifest = fs::read_to_string(target.join("Cargo.toml")).unwrap();
        assert!(manifest.contains(&format!("name = \"fret-{template}\"")));
        assert!(manifest.contains("[workspace]"));
        assert!(manifest.contains("https://github.com/fret-ui/fret"));
        assert!(!manifest.contains("path ="), "{manifest}");
        let main = fs::read_to_string(target.join("src/main.rs")).unwrap();
        assert!(main.contains("../ui/main.fret"));
        let source = fs::read_to_string(target.join("ui/main.fret")).unwrap();
        assert!(
            source.starts_with("@fret(1)\n") && source.contains(control),
            "{source}"
        );
        assert_success(&fret(
            &target,
            &[
                "check",
                "ui/main.fret",
                "--entry",
                "Main",
                "--builtin",
                "--deny-warnings",
            ],
        ));
    }
}

#[test]
fn defaults_to_the_current_directory_and_preserves_unrelated_files() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("notes.txt");
    fs::write(&keep, "keep this").unwrap();
    assert_success(&fret(dir.path(), &["init", "--template=app"]));
    assert!(dir.path().join("Cargo.toml").is_file());
    assert_eq!(fs::read_to_string(keep).unwrap(), "keep this");
}

#[test]
fn a_conflicting_project_file_prevents_partial_scaffolding() {
    let dir = tempfile::tempdir().unwrap();
    let ui = dir.path().join("ui");
    fs::create_dir(&ui).unwrap();
    fs::write(ui.join("main.fret"), "existing source").unwrap();

    let output = fret(dir.path(), &["init", "--template", "studio", "."]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("main.fret") && stderr.contains("already exists"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(ui.join("main.fret")).unwrap(),
        "existing source"
    );
    assert!(!dir.path().join("Cargo.toml").exists());
    assert!(!dir.path().join("src").exists());
}
