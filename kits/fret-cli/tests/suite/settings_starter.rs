use std::{fs, io::Cursor, path::Path, process::Command};

const SETTINGS: &[u8] = include_bytes!("../../../../examples/settings-starter/ui/settings.fret");
const PREVIEW_DATA: &[u8] = include_bytes!("../../../../examples/settings-starter/ui/preview.json");

fn fret(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fret {args:?} exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    output.stdout
}

#[test]
fn copied_settings_asset_passes_static_checks_and_renders_on_cpu() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("fret.toml"),
        "[package]\nname = 'settings_starter'\nversion = '0.1.0'\nrole = 'app'\nentry = 'src/settings.fret'\n",
    )
    .unwrap();
    fs::write(dir.path().join("src/settings.fret"), SETTINGS).unwrap();
    fs::write(dir.path().join("preview.json"), PREVIEW_DATA).unwrap();

    fret(
        dir.path(),
        &["check", "src/settings.fret", "--deny-warnings"],
    );
    let report = fret(
        dir.path(),
        &[
            "preview",
            "src/settings.fret",
            "--check",
            "--backend",
            "cpu",
            "--size",
            "420x260",
            "--scale",
            "1",
            "--data",
            "preview.json",
            "--format=json",
            "-o",
            "preview.png",
        ],
    );
    let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
    for phase in ["static", "mount", "layout", "semantics", "pixels"] {
        assert_eq!(report["phases"][phase], "passed", "{report}");
    }
    let png = fs::read(dir.path().join("preview.png")).unwrap();
    let reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
    assert_eq!(reader.info().size(), (420, 260));
}
