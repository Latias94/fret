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
    assert_eq!(count(&tokens), 89);
}
