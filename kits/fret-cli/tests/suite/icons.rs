use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use fret_render::{
    Icon, IconPath, IconStyle,
    raster::{IconRasterSize, IconRasterizer},
};

const LINE: &str = r#"<svg viewBox="0 0 24 24"><line x1="4" y1="4" x2="20" y2="20"/></svg>"#;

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
fn imports_only_selected_centerlines_into_a_checkable_token_module() {
    let dir = tempfile::tempdir().unwrap();
    let svg = dir.path().join("svg");
    fs::create_dir(&svg).unwrap();
    fs::write(svg.join("2fa.svg"), LINE).unwrap();
    fs::write(svg.join("unselected.svg"), "broken SVG").unwrap();
    fs::write(
        svg.join("all-shapes.svg"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"
     fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round">
  <!-- An invisible canvas path like the one in Tabler icons. -->
  <path stroke="none" fill="none" d="M0 0h24v24H0z"/>
  <line x1="2" y1="2" x2="6" y2="2"/>
  <path d="m8 2 2 3 2-3"/>
  <circle cx="17" cy="5" r="2"/>
  <rect x="2" y="8" width="7" height="5" rx="1"/>
  <polyline points="2,19 6,15 10,19"/>
  <polygon points="16,10 21,13 17,18"/>
</svg>"#,
    )
    .unwrap();

    let args = [
        "icons",
        "import",
        "svg",
        "--select",
        "all-shapes",
        "2fa.svg",
    ];
    let stdout = fret(dir.path(), &args);
    assert_success(&stdout);
    let module = std::str::from_utf8(&stdout.stdout).unwrap();
    assert!(module.starts_with("@fret(1)\n\nexport tokens Icons {\n"));
    let tokens: Vec<_> = module
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .collect();
    assert_eq!(tokens.len(), 2, "{module}");
    assert!(tokens[0].starts_with("\"2fa\": String = \""), "{module}");
    assert!(
        tokens[1].starts_with("\"all-shapes\": String = \""),
        "{module}"
    );
    assert!(!module.contains("M0 0h24v24H0z"));
    for token in tokens {
        let path = token
            .split_once(" = \"")
            .unwrap()
            .1
            .strip_suffix('"')
            .unwrap();
        let icon = Icon::new([IconPath::new(
            path.to_owned(),
            IconStyle::Stroke { width: 1.0 },
        )]);
        let size = IconRasterSize::new(&icon, Icon::DEFAULT_VIEW_BOX, [1.0; 2], 256).unwrap();
        assert!(
            IconRasterizer::default().render(&icon, size, &mut Default::default()),
            "{path}"
        );
    }

    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("fret.toml"),
        "[package]\nname = 'imported_icons'\nversion = '0.1.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    )
    .unwrap();
    let mut args = args.to_vec();
    args.extend(["-o", "src/icons.fret"]);
    let file = fret(dir.path(), &args);
    assert_success(&file);
    assert!(file.stdout.is_empty());
    assert_eq!(
        fs::read(dir.path().join("src/icons.fret")).unwrap(),
        stdout.stdout
    );
    fs::write(
        dir.path().join("src/main.fret"),
        r#"@fret(1)
import { Icons } from "./icons.fret"

export component Main() {
    row() {
        icon(path: $Icons["all-shapes"], stroke_width: 1px, size: 24px, a11y: .decorative)
        icon(path: $Icons["2fa"], stroke_width: 1px, size: 24px, a11y: .decorative)
    }
}
"#,
    )
    .unwrap();
    assert_success(&fret(
        dir.path(),
        &["check", "src/main.fret", "--deny-warnings"],
    ));
}

#[test]
fn a_failed_selection_keeps_existing_output_intact() {
    let dir = tempfile::tempdir().unwrap();
    let svg = dir.path().join("svg");
    fs::create_dir(&svg).unwrap();
    fs::write(svg.join("good.svg"), LINE).unwrap();
    fs::write(
        svg.join("z-broken.svg"),
        r#"<svg viewBox="0 0 24 24"><path d="M4 4 L9"/></svg>"#,
    )
    .unwrap();
    fs::write(dir.path().join("existing.fret"), "existing output").unwrap();

    for (name, diagnostic) in [
        ("z-broken", "z-broken.svg"),
        ("missing", "missing.svg"),
        ("../outside", "invalid icon name"),
        ("a\\b", "invalid icon name"),
        ("con", "invalid icon name"),
    ] {
        let output = fret(
            dir.path(),
            &[
                "icons",
                "import",
                "svg",
                "--select",
                "good",
                name,
                "-o",
                "existing.fret",
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{name}");
        assert!(output.stdout.is_empty());
        assert!(stderr.contains(diagnostic), "{name}: {stderr}");
        assert_eq!(
            fs::read_to_string(dir.path().join("existing.fret")).unwrap(),
            "existing output"
        );
    }
}

#[cfg(unix)]
#[test]
fn selected_files_must_be_regular_files_in_the_svg_directory() {
    let dir = tempfile::tempdir().unwrap();
    let svg = dir.path().join("svg");
    fs::create_dir(&svg).unwrap();
    fs::write(dir.path().join("outside.svg"), LINE).unwrap();
    std::os::unix::fs::symlink("../outside.svg", svg.join("alias.svg")).unwrap();

    let output = fret(dir.path(), &["icons", "import", "svg", "--select", "alias"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("alias.svg") && stderr.contains("regular file"),
        "{stderr}"
    );
}
