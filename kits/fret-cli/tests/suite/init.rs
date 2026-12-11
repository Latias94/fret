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
        ("hud", "wraps headless::HoldButton"),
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
        let manifest = fs::read_to_string(target.join("fret.toml")).unwrap();
        assert!(manifest.contains("[package]"), "{manifest}");
        assert!(
            manifest.contains(&format!("name = \"fret_{template}\"")),
            "{manifest}"
        );
        assert!(manifest.contains("role = \"app\""), "{manifest}");
        assert!(manifest.contains("entry = \"src/main.fret\""), "{manifest}");
        if template != "hud" {
            assert!(
                manifest.contains(&format!("\"@fret_ui/{template}\"")),
                "{manifest}"
            );
        }
        let main = fs::read_to_string(target.join("src/main.rs")).unwrap();
        assert!(main.contains("FretBundle::from_fretb"));
        let source = fs::read_to_string(target.join("src/main.fret")).unwrap();
        assert!(
            source.starts_with("@fret(1)\n") && source.contains(control),
            "{source}"
        );
        assert_success(&fret(
            &target,
            &[
                "check",
                "src/main.fret",
                "--entry",
                "Main",
                "--builtin",
                "--deny-warnings",
            ],
        ));
        assert_success(&fret(
            &target,
            &["build", "src/main.fret", "--builtin", "-o", "ui.fretb"],
        ));
        let bundle = fret_data::runtime::FretBundle::from_fretb(
            &fs::read(target.join("ui.fretb")).unwrap(),
            &Default::default(),
        )
        .unwrap();
        bundle
            .mount(
                "Main",
                &mut fret_core::UiTree::new(),
                &mut fret_data::DataStore::new(),
                Default::default(),
            )
            .unwrap();
    }
}

#[test]
fn defaults_to_the_current_directory_and_preserves_unrelated_files() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("notes.txt");
    fs::write(&keep, "keep this").unwrap();
    assert_success(&fret(dir.path(), &["init", "--template=app"]));
    assert!(dir.path().join("Cargo.toml").is_file());
    assert!(dir.path().join("fret.toml").is_file());
    assert_eq!(fs::read_to_string(keep).unwrap(), "keep this");
}

#[test]
fn a_conflicting_project_file_prevents_partial_scaffolding() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("main.fret"), "existing source").unwrap();

    let output = fret(dir.path(), &["init", "--template", "studio", "."]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("main.fret") && stderr.contains("already exists"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(source.join("main.fret")).unwrap(),
        "existing source"
    );
    assert!(!dir.path().join("Cargo.toml").exists());
    assert!(!dir.path().join("fret.toml").exists());
    assert!(!source.join("main.rs").exists());
}
