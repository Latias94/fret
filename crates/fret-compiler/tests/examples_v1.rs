use std::{
    fs,
    path::{Path, PathBuf},
};

use fret_compiler::{CompileOptions, MemoryPackageFs, Severity, compile_package, format_source};
use fret_loader::{BundleRole, SafeBytes, SectionKind, blake3_128_domain, verify_fretb_envelope};
use fret_syntax::{
    SyntaxKind,
    ast::{AstNode, Component},
};

const ENTRIES: &[(&str, &[&str])] = &[
    (
        "editor.fret",
        &["EditorWorkspace", "EditorConsole", "EditorPreview"],
    ),
    ("hud.fret", &["PlayerHud"]),
    ("phantom_hud.fret", &["PhantomHud"]),
    ("sandbox_hud.fret", &["SandboxHud"]),
    ("settings-starter/ui/settings.fret", &["Settings"]),
    ("three_kingdoms_menu.fret", &["ThreeKingdomsMenu"]),
];
const HUD_THEME: &str = "hud_theme.fret";

fn files_in(directory: &Path, paths: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files_in(&entry.path(), paths)?;
        } else {
            paths.push(entry.path());
        }
    }
    Ok(())
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()))
}

fn virtual_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn compiled_components<'a>(bytes: &'a [u8], options: &CompileOptions) -> Vec<&'a str> {
    let (header, sections) = verify_fretb_envelope(
        bytes,
        None,
        &options.mount_profile,
        blake3_128_domain,
        |_, _| false,
    )
    .expect("valid example .fretb envelope");
    assert_eq!(header.role, BundleRole::App);
    let section = |kind| {
        SafeBytes(
            sections
                .iter()
                .flatten()
                .find(|entry| entry.kind == kind)
                .and_then(|entry| entry.slice(bytes))
                .unwrap_or_else(|| panic!("missing {kind:?} section")),
        )
    };
    let strings = section(SectionKind::StringAndSymPool);
    let string_data = 32 + strings.u32_le(0).unwrap() as usize * 8;
    let rom = section(SectionKind::TemplateRom);
    let mut offset = 16;
    let mut components = Vec::new();
    for _ in 0..rom.u32_le(0).unwrap() {
        let name = rom.u32_le(offset + 4).unwrap() as usize;
        let bindings = rom.u32_le(offset + 8).unwrap() as usize;
        let records = rom.u32_le(offset + 12).unwrap();
        offset += 16;
        assert_ne!(records, 0, "empty component in TemplateRom");
        assert_eq!(rom.u16_le(offset), Some(SyntaxKind::Component as u16));

        let string_entry = 32 + name * 8;
        let start = string_data + strings.u32_le(string_entry).unwrap() as usize;
        let len = strings.u32_le(string_entry + 4).unwrap() as usize;
        components.push(std::str::from_utf8(strings.slice(start, len).unwrap()).unwrap());

        for _ in 0..records {
            let refs = usize::from(rom.u16_le(offset + 2).unwrap());
            let words = usize::from(rom.u16_le(offset + 18).unwrap());
            offset += 20 + (refs + words) * 4;
        }
        offset += bindings * 20;
    }
    components
}

#[test]
fn examples_compile() {
    let root = repo_root();
    let options = CompileOptions::default();
    let mut failures = Vec::new();
    for &(entry, components) in ENTRIES {
        let file = Path::new(entry).file_name().unwrap().to_str().unwrap();
        let mut package = MemoryPackageFs::new();
        let mut manifest = format!(
            "[package]\nname = \"example\"\nversion = \"1.0.0\"\nrole = \"app\"\nentry = \"src/{file}\"\n"
        );
        let source = read(&root.join("examples").join(entry));
        package.insert_text(format!("example/src/{file}"), &source);
        if entry == "hud.fret" {
            package.insert_text(
                format!("example/src/{HUD_THEME}"),
                read(&root.join("examples").join(HUD_THEME)),
            );
        }
        if entry == "editor.fret" {
            manifest.push_str(
                "\n[dependencies]\n\"@fret_ui/studio\" = { path = \"../registries/fret-ui-studio\" }\n",
            );
            for registry in ["fret-ui-studio", "fret-ui-icons"] {
                let mut files = Vec::new();
                files_in(&root.join("registries").join(registry), &mut files)
                    .expect("discover Studio package resources");
                for path in files {
                    let relative = virtual_path(path.strip_prefix(&root).unwrap());
                    package.insert_bytes(relative, fs::read(&path).unwrap());
                }
            }
        }
        package.insert_text("example/fret.toml", manifest);

        let output = compile_package(&package, "example", None, &options);
        let Some(bytes) = output.fretb.filter(|_| {
            !output
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error)
        }) else {
            failures.push(format!("{entry}: {:#?}", output.diagnostics));
            continue;
        };

        let compiled = compiled_components(&bytes, &options);
        // TemplateRom stores both public and private components. Check source visibility too.
        let parsed = fret_syntax::parse(&source);
        let exported: Vec<_> = parsed
            .root()
            .children()
            .filter_map(Component::cast)
            .filter(|component| component.visibility().is_some_and(|v| !v.is_package()))
            .map(|component| component.name().unwrap().syntax().text().to_owned())
            .collect();
        for &name in components {
            if !compiled.contains(&name) {
                failures.push(format!("{entry}: missing {name} in .fretb TemplateRom"));
            }
            if !exported.iter().any(|component| component == name) {
                failures.push(format!("{entry}: {name} must be publicly exported"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_example_module_is_canonically_formatted() {
    let examples = repo_root().join("examples");
    let mut paths = Vec::new();
    files_in(&examples, &mut paths).expect("discover example modules");
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "fret")
    });
    paths.sort();

    let mut expected: Vec<_> = ENTRIES.iter().map(|&(entry, _)| entry).collect();
    expected.push(HUD_THEME);
    expected.sort_unstable();
    let actual: Vec<_> = paths
        .iter()
        .map(|path| virtual_path(path.strip_prefix(&examples).unwrap()))
        .collect();
    assert_eq!(
        actual, expected,
        "update the compile coverage for new modules"
    );

    for (path, name) in paths.iter().zip(actual) {
        let source = read(path);
        let formatted = format_source(&source).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(formatted == source, "{name} is not in canonical format");
    }
}
