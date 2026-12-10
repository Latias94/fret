use std::{fs, path::Path};

use fret_bindgen::{Options, generate, generate_with_provider, write_symbol_index};
use fret_data::{
    asset::{AssetBytes, AssetUri, MemoryAssetProvider, PackageRoots},
    parse_blueprint,
};

fn rust_line(code: &str, declaration: &str) -> usize {
    code.lines()
        .position(|line| line.trim() == declaration)
        .unwrap_or_else(|| panic!("missing Rust declaration {declaration}"))
        + 1
}

#[test]
fn index_links_authored_names_to_final_rust_lines_under_aliases_and_wrapping() {
    const ROOT: &str = concat!(
        "\u{feff}@fret(1)\r\n// 示例 🛰\r\n",
        "import { Panel as Hud, Frame as Report } from \"defs.fret\"\r\n",
        "extern readonly /* sample /* nested */ */ sample: Report = \"engine.sample\"\r\n",
        "action /* tap é */ tap() = \"engine.tap\"\r\n",
    );
    const DEFS: &str = concat!(
        "@fret(1)\r\n/// Télémétrie.\r\n",
        "export struct /* Frame */ Frame @deprecated(note: \"Old frame\") { ticks: Int }\r\n",
        "export template Panel { box; }\r\n",
    );
    let root = AssetUri::new("ui/main.fret").unwrap();
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    provider
        .insert(root.as_str(), AssetBytes::Static(ROOT.as_bytes()))
        .unwrap();
    provider
        .insert("ui/defs.fret", AssetBytes::Static(DEFS.as_bytes()))
        .unwrap();
    let mut options = Options {
        module: Some("ui".into()),
        ..Options::default()
    };
    options
        .path_names
        .insert("engine.sample".into(), "frame".into());
    options
        .action_names
        .insert("engine.tap".into(), "press".into());
    let generated = generate_with_provider(&mut provider, &root, &options)
        .unwrap()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    let rust_path = Path::new("target/generated/ui.rs");
    generated
        .write_if_changed(directory.path().join(rust_path))
        .unwrap();
    let output = (&generated, rust_path, None);
    assert!(write_symbol_index(&target, [output]).unwrap());
    assert!(!write_symbol_index(&target, [output]).unwrap());
    let index = fs::read_to_string(target.join(".fret-index.json")).unwrap();
    assert!(index.starts_with("{\"version\":1,\"entries\":["));

    for (uri, offset, symbol, kind, rust) in [
        (
            "ui/defs.fret",
            DEFS.find("Frame @deprecated").unwrap(),
            "Report",
            "struct",
            "pub struct Report {",
        ),
        (
            "ui/defs.fret",
            DEFS.find("Panel {").unwrap(),
            "HUD",
            "template",
            "pub const HUD: &str = \"Hud\";",
        ),
        (
            "ui/main.fret",
            ROOT.find("sample: Report").unwrap(),
            "frame",
            "extern",
            "pub frame: ReadSchemaPath<Report>,",
        ),
        (
            "ui/main.fret",
            ROOT.find("sample: Report").unwrap(),
            "Block",
            "extern",
            "pub struct Block {",
        ),
        (
            "ui/main.fret",
            ROOT.find("tap()").unwrap(),
            "Press",
            "action",
            "Press,",
        ),
    ] {
        let line = rust_line(&generated.code, rust);
        assert!(index.contains(&format!(
            "{{\"fret_uri\":\"{uri}\",\"fret_offset\":{offset},\"symbol\":\"{symbol}\",\"kind\":\"{kind}\",\"rust_path\":\"target/generated/ui.rs\",\"rust_line\":{line}}}"
        )), "{index}");
    }
}

#[test]
fn inline_index_uses_the_supplied_uri_and_escapes_json_strings() {
    let source = "@fret(1)\n// café\nextern readonly hp: Number\n";
    let generated = generate(&parse_blueprint(source).unwrap(), &Options::default()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let uri = AssetUri::new("ui/hud.fret").unwrap();
    let rust_path = Path::new("out/\"hud\".rs");
    assert!(write_symbol_index(directory.path(), [(&generated, rust_path, Some(&uri))]).unwrap());
    let actual = fs::read_to_string(directory.path().join(".fret-index.json")).unwrap();
    let offset = source.find("hp:").unwrap();
    let line = rust_line(&generated.code, "pub hp: ReadKey<::core::primitive::f64>,");
    assert_eq!(
        actual,
        format!(
            "{{\"version\":1,\"entries\":[{{\"fret_uri\":\"ui/hud.fret\",\"fret_offset\":{offset},\"symbol\":\"hp\",\"kind\":\"extern\",\"rust_path\":\"out/\\\"hud\\\".rs\",\"rust_line\":{line}}}]}}\n"
        )
    );
}

#[test]
fn index_collects_multiple_outputs_and_refreshes_source_only_changes() {
    let source = "@fret(1)\nextern readonly hp: Number\n";
    let moved_source = source.replace("extern", "// Keep the current health.\nextern");
    let options = Options::default();
    let old = generate(&parse_blueprint(source).unwrap(), &options).unwrap();
    let moved = generate(&parse_blueprint(&moved_source).unwrap(), &options).unwrap();
    assert_eq!(old.code, moved.code);

    let action = generate(
        &parse_blueprint("@fret(1)\naction run()\n").unwrap(),
        &options,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let hud = AssetUri::new("hud.fret").unwrap();
    let game = AssetUri::new("game.fret").unwrap();
    let other = (&action, Path::new("game.rs"), Some(&game));
    let original = (&old, Path::new("hud.rs"), Some(&hud));
    let updated = (&moved, Path::new("hud.rs"), Some(&hud));
    let index_path = directory.path().join(".fret-index.json");

    assert!(write_symbol_index(directory.path(), [original, other]).unwrap());
    assert!(!write_symbol_index(directory.path(), [other, original, other]).unwrap());
    assert!(write_symbol_index(directory.path(), [other, updated]).unwrap());
    let index = fs::read_to_string(index_path).unwrap();
    assert_eq!(index.matches("\"fret_uri\"").count(), 2);
    let offset = moved_source.find("hp:").unwrap();
    assert!(index.contains(&format!(
        "\"fret_uri\":\"hud.fret\",\"fret_offset\":{offset}"
    )));
    assert!(index.contains("\"rust_path\":\"game.rs\""));
}
