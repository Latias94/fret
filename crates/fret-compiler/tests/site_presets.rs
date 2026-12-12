use std::fs;
use std::path::{Path, PathBuf};

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package, format_source};
use fret_loader::{blake3_128_domain, verify_fretb_envelope};

const APP_MANIFEST: &str = r#"
[package]
name = "site_example"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
"#;

#[track_caller]
fn verify_module(label: &str, source: &str) -> String {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", APP_MANIFEST);
    fs.insert_text("src/main.fret", source);

    let options = CompileOptions::default();
    let output = compile_package(&fs, "", None, &options);
    assert!(
        output.diagnostics.is_empty(),
        "{label} must compile with zero errors and warnings:\n{:#?}",
        output.diagnostics
    );
    let bundle = output
        .fretb
        .unwrap_or_else(|| panic!("{label} did not emit a .fretb bundle"));
    verify_fretb_envelope(
        &bundle,
        None,
        &options.mount_profile,
        blake3_128_domain,
        |_, _| false,
    )
    .unwrap_or_else(|error| panic!("{label} emitted an invalid .fretb envelope: {error}"));

    let formatted =
        format_source(source).unwrap_or_else(|error| panic!("{label} failed to format: {error}"));
    let reformatted = format_source(&formatted)
        .unwrap_or_else(|error| panic!("{label} failed to format a second time: {error}"));
    assert_eq!(
        reformatted, formatted,
        "{label} formatter is not idempotent"
    );
    formatted
}

fn collect_modules(directory: &Path, paths: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_modules(&path, paths)?;
        } else if path.extension().is_some_and(|ext| ext == "fret") {
            paths.push(path);
        }
    }
    Ok(())
}

#[test]
fn all_site_demo_modules_compile_format_and_verify() {
    let demos = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../site/demos");
    let mut paths = Vec::new();
    collect_modules(&demos, &mut paths).expect("discover .fret modules under site/demos");
    paths.sort();
    let actual: Vec<String> = paths
        .iter()
        .map(|path| {
            path.strip_prefix(&demos)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    let expected = vec![
        "gallery/stories/app.fret",
        "gallery/stories/studio.fret",
        "playground/presets/backdrop-blur.fret",
        "playground/presets/dual-skin.fret",
        "playground/presets/focus-draft.fret",
        "playground/presets/game-hud.fret",
        "playground/presets/virtual-list.fret",
    ];
    assert_eq!(
        actual, expected,
        "site/demos .fret inventory drifted from expected presets and stories"
    );
    for (path, label) in paths.iter().zip(actual.iter()) {
        let source = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("could not read {label}: {error}"));
        let formatted = verify_module(label, &source);
        assert_eq!(formatted, source, "{label} must match `fret fmt` output");
    }
    println!("Verified {} site demo modules", paths.len());
}

#[test]
fn all_readme_fret_examples_compile_format_and_verify() {
    let markdown = include_str!("../../../README.md");
    let mut lines = markdown.lines().enumerate();
    let mut count = 0;
    while let Some((line, text)) = lines.next() {
        let marker = text.trim();
        let info = marker.trim_start_matches('`');
        let fence = &marker[..marker.len() - info.len()];
        if fence.len() < 3 {
            continue;
        }
        let is_fret = info.split_whitespace().next() == Some("fret");
        let mut source = String::new();
        let mut closed = false;
        for (_, body) in lines.by_ref() {
            if body
                .trim()
                .strip_prefix(fence)
                .is_some_and(|suffix| suffix.bytes().all(|byte| byte == b'`'))
            {
                closed = true;
                break;
            }
            if is_fret {
                source.push_str(body);
                source.push('\n');
            }
        }
        let label = format!("README.md:{}", line + 1);
        assert!(closed, "{label} has an unterminated code fence");
        if is_fret {
            verify_module(&label, &source);
            count += 1;
        }
    }
    assert!(count > 0, "expected a fenced fret example in README.md");
    println!("Verified {count} fenced README.md Fret examples");
}
