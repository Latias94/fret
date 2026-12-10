use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::UiTree;
use fret_data::asset::{AssetBytes, AssetUri, MemoryAssetProvider, load_blueprint_with_policy};
use fret_data::omega::OmegaBundle;
use fret_data::{DataStore, SandboxPolicy};
use fret_render::Color;

fn palette(entry: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'palette'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", entry);
    fs.insert_text(
        "src/widgets.fret",
        r##"@fret(1)
export tokens Palette as p { ink: Color = #ffffff; opacity: Number = 1.0 }
export component Panel() { row(bg: $p.ink, opacity: $p.opacity) }
"##,
    );
    fs.insert_text(
        "src/palettes/nord.fret",
        r##"@fret(1)
import { Palette } from "../widgets.fret"
export theme nord for Palette { ink = #000000; opacity = 0.25 }
"##,
    );
    fs.insert_text(
        "src/alternates/dawn.fret",
        r##"@fret(1)
import { Palette } from "../widgets.fret"
import { nord } from "../palettes/nord.fret"
export theme dawn for Palette extends nord { opacity = 0.75 }
"##,
    );
    fs
}

#[test]
fn named_palettes_import_from_explicit_paths_and_inherit_their_base() {
    let fs = palette(
        r#"@fret(1)
import "./widgets.fret" as kit
import { nord } from "./palettes/nord.fret"
import { dawn } from "./alternates/dawn.fret"
export component Main() {
    kit::Panel &base()
    col @theme(apply: nord) {
        kit::Panel &dark()
        col @theme(apply: dawn) { kit::Panel &light() }
    }
}
"#,
    );
    let bundle = OmegaBundle::compile_package(&fs, "", None, &CompileOptions::default()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    for (handle, expected_ink, expected_opacity) in [
        ("base", Color::WHITE, 1.0),
        ("dark", Color::BLACK, 0.25),
        ("light", Color::BLACK, 0.75),
    ] {
        let style = tree.style(mount.named_node(handle).unwrap()).unwrap();
        assert_eq!(style.background, expected_ink, "{handle}");
        assert_eq!(style.opacity, expected_opacity, "{handle}");
    }
}

#[test]
fn colliding_namespace_aliases_report_the_authored_module() {
    let source = r#"@fret(1)
import "./widgets.fret" as ui
import "./palettes/nord.fret" as ui
export component Main() { row }
"#;
    let output = compile_package(&palette(source), "", None, &CompileOptions::default());
    assert!(output.fretb.is_none());
    assert!(
        output.diagnostics.iter().any(|diag| {
            diag.path == "src/main.fret" && diag.span.is_some() && diag.message.contains("ui")
        }),
        "{:#?}",
        output.diagnostics
    );
}

#[test]
fn restricted_imports_do_not_suggest_an_ungranted_path() {
    let uri = AssetUri::new("main.fret").unwrap();
    let mut provider = MemoryAssetProvider::default();
    provider
        .insert(
            uri.as_str(),
            AssetBytes::Static(
                b"@fret(1)\nimport \"./high-contrast.fret\"\nexport component Main() { row }\n",
            ),
        )
        .unwrap();
    provider
        .insert(
            "high_contrast.fret",
            AssetBytes::Static(b"@fret(1)\nexport tokens Palette { ink: Color = #ffffff }\n"),
        )
        .unwrap();
    let mut policy = SandboxPolicy::default();
    policy
        .allow_asset(uri.as_str())
        .allow_asset("high-contrast.fret");
    let error = load_blueprint_with_policy(&mut provider, &uri, &policy).unwrap_err();
    assert!(error.message.contains("high-contrast.fret"), "{error}");
    assert!(!error.message.contains("high_contrast.fret"), "{error}");
    assert!(
        error
            .diagnostics
            .iter()
            .all(|item| item.suggestion.is_none())
    );
}
