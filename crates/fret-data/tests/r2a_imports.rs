#![cfg(feature = "source")]

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::UiTree;
use fret_data::omega::{OmegaBundle, OmegaMountOptions};
use fret_data::{DataStore, parse_blueprint};
use fret_render::Color;

#[test]
fn relative_component_imports_and_reexports_mount_through_abi_v1() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'imports'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text(
        "src/main.fret",
        r#"@fret(1)
import { Card } from "./barrel.fret"
export component Main() { col &content { Card(label: "from import") } }
"#,
    );
    fs.insert_text(
        "src/barrel.fret",
        r#"@fret(1)
export import { Card } from "./card.fret"
"#,
    );
    fs.insert_text(
        "src/card.fret",
        r#"@fret(1)
export component Card(label: String) { text(label) }
"#,
    );
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    let bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    let bundle = OmegaBundle::from_fretb(&bytes, &Default::default()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, OmegaMountOptions::default())
        .unwrap();
    let content = mount.named_node("content").unwrap();
    assert_eq!(tree.children(content).len(), 1);
    assert_eq!(
        tree.text_content(tree.children(content)[0])
            .unwrap()
            .as_str(),
        "from import"
    );
}

#[test]
fn invalid_relative_imports_report_the_frozen_package_boundary() {
    let error =
        parse_blueprint("@fret(1)\nimport \"../outside.fret\"\nexport component Main() { row }")
            .unwrap_err();
    assert!(error.message.starts_with("E604:"), "{error}");
}

const PRESENTATION: &str = r##"@fret(1)
export tokens Colors as palette { fill: Color = #ffffff }
theme private_theme for Colors { fill = #ff0000 }
export theme accent for Colors { fill = #0000ff }
keyframes private_frames { from { opacity: 0.0 } to { opacity: 1.0 } }
export keyframes reveal { from { opacity: 0.25 } to { opacity: 0.75 } }
export component Panel() {
    row(bg: $palette.fill) @theme(apply: private_theme)
        @animation(track: "private", frames: private_frames, duration: 200ms, curve: .linear)
}
"##;

fn presentation(entry: &str, barrel: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'imports'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", entry);
    fs.insert_text("src/barrel.fret", barrel);
    fs.insert_text("src/presentation.fret", PRESENTATION);
    fs
}

#[test]
fn imported_themes_and_keyframes_keep_their_declaring_module() {
    let fs = presentation(
        r#"@fret(1)
import "./barrel.fret" as ui
export component Main() {
    ui::Panel &internal()
    row &public(bg: $ui::Colors.fill) @theme(apply: ui::accent)
        @animation(track: "public", frames: ui::reveal, duration: 200ms, curve: .linear)
}
"#,
        r#"@fret(1)
export import { Panel, Colors, accent, reveal } from "./presentation.fret"
"#,
    );
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let internal = mount.named_node("internal").unwrap();
    let public = mount.named_node("public").unwrap();
    assert_eq!(
        tree.style(internal).unwrap().background,
        Color::from_srgb8(255, 0, 0, 255)
    );
    assert_eq!(
        tree.style(public).unwrap().background,
        Color::from_srgb8(0, 0, 255, 255)
    );
    assert_eq!(tree.style(internal).unwrap().opacity, 0.0);
    assert_eq!(tree.style(public).unwrap().opacity, 0.25);
    assert!(tree.tick_animations(0.1));
    assert_eq!(tree.style(internal).unwrap().opacity, 0.5);
    assert_eq!(tree.style(public).unwrap().opacity, 0.5);
}

#[test]
fn private_themes_and_keyframes_cannot_be_reexported() {
    for name in ["private_theme", "private_frames"] {
        let fs = presentation(
            "@fret(1)\nimport \"./barrel.fret\" as ui\nexport component Main() { row }",
            &format!("@fret(1)\nexport import {{ {name} }} from \"./presentation.fret\""),
        );
        let output = compile_package(&fs, "", None, &CompileOptions::default());
        assert!(output.fretb.is_none(), "{name}");
        assert!(
            output.diagnostics.iter().any(|diag| {
                diag.path == "src/barrel.fret" && diag.message.contains(name) && diag.span.is_some()
            }),
            "{:#?}",
            output.diagnostics
        );
    }
}

#[test]
fn reexports_deduplicate_a_diamond_and_reject_conflicting_definitions() {
    let mut fs = presentation(
        r#"@fret(1)
import { Panel } from "./barrel.fret"
export component Main() { Panel() }
"#,
        r#"@fret(1)
export import "./left.fret"
export import "./right.fret"
"#,
    );
    let same = r#"@fret(1)
export import { Panel } from "./presentation.fret"
"#;
    fs.insert_text("src/left.fret", same);
    fs.insert_text("src/right.fret", same);
    OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();

    fs.insert_text(
        "src/right.fret",
        "@fret(1)\nexport component Panel() { row }",
    );
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    assert!(output.fretb.is_none());
    assert!(
        output
            .diagnostics
            .iter()
            .any(|diag| diag.path == "src/barrel.fret" && diag.message.contains("Panel")),
        "{:#?}",
        output.diagnostics
    );
}
