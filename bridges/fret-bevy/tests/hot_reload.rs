//! Public asset provider coverage for binary mounts and retained source reloads.

use fret_bevy::{BevyAssetProvider, BevyAssetUpdate, BevyViewport};
use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{LayoutPass, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{TextContent, TextLayoutCache},
};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetStatus, LoadOutcome, load_blueprint, poll_asset},
    hot_reload::{LiveBlueprint, ReloadOutcome},
    patch::mount_blueprint,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::{Color, DrawCmd, DrawList};

#[test]
fn binary_asset_mounts_and_extracts_in_a_bevy_view() {
    let mut package = MemoryPackageFs::new();
    package.insert_text(
        "fret.toml",
        "[package]\nname = 'bevy_hud'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    package.insert_text(
        "src/main.fret",
        "@fret(1)\nexport component Main() { frame(w: 32dp, h: 24dp, bg: #ffffff) {} }\n",
    );
    let output = compile_package(&package, "", None, &CompileOptions::default());
    let bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));

    let mut assets = BevyAssetProvider::default();
    let uri = assets
        .publish(
            "ui/main.fretb",
            BevyAssetUpdate::Ready(AssetBytes::Shared(bytes.into())),
        )
        .unwrap();
    let AssetStatus::Ready { bytes, .. } = poll_asset(&mut assets, &uri) else {
        panic!("the compiled bundle is ready");
    };

    let options = BundleMountOptions::default();
    let bundle = FretBundle::from_fretb(bytes.as_ref(), &options.profile).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let mapping = BevyViewport::new([64, 48], 2.0).mapping();
    tree.layout(
        LayoutPass::new(ViewportMetrics::from(mapping))
            .for_root(mount.root(), RootSizing::Surface)
            .with_mapping(mapping),
    );
    let mut draws = DrawList::new();
    extract_draw_list(
        &tree,
        mount.root(),
        &mut TextLayoutCache::default(),
        &mut PaintCache::default(),
        mapping.scale(),
        &mut draws,
    );
    assert!(matches!(
        draws.commands(),
        [DrawCmd::SdfQuad { fill, .. }] if *fill == Color::WHITE
    ));
}

#[test]
fn asset_events_reload_an_import_without_remounting_the_tree() {
    const ENTRY: &[u8] = br#"@fret(1)
import "./label.fret" as label
export component Main() {
    text("HUD")
    label::Label()
}
"#;
    const BEFORE: &[u8] = b"@fret(1)\nexport component Label() { text(\"Before\") }\n";
    const AFTER: &[u8] = b"@fret(1)\nexport component Label() { text(\"After\") }\n";
    const LABEL: &str = "ui/label.fret";

    let mut assets = BevyAssetProvider::default();
    let entry = assets
        .publish(
            "ui/main.fret",
            BevyAssetUpdate::Ready(AssetBytes::Static(ENTRY)),
        )
        .unwrap();
    assets.publish(LABEL, BevyAssetUpdate::Pending).unwrap();
    assert!(matches!(
        load_blueprint(&mut assets, &entry).unwrap(),
        LoadOutcome::Pending { uris, .. } if uris.iter().any(|uri| uri.as_str() == LABEL)
    ));
    let label = assets
        .publish(LABEL, BevyAssetUpdate::Ready(AssetBytes::Static(BEFORE)))
        .unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &entry).unwrap() else {
        panic!("the entry and its import are ready");
    };
    let mut live = LiveBlueprint::new(entry, &blueprint);
    assert!(live.watches(&label));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let root = mount.root();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(surface, root).unwrap();
    let label_node = tree.children(root)[1];
    assert!(matches!(
        tree.text_content(label_node),
        Some(TextContent::Plain(text)) if text == "Before"
    ));

    assets.publish(LABEL, BevyAssetUpdate::Pending).unwrap();
    assert_eq!(
        live.reload(&mut assets, &mut tree, surface, &mut store, &mut mount)
            .unwrap(),
        ReloadOutcome::Pending
    );
    assert!(matches!(
        tree.text_content(label_node),
        Some(TextContent::Plain(text)) if text == "Before"
    ));

    assets
        .publish(
            LABEL,
            BevyAssetUpdate::Ready(AssetBytes::Static(b"@fret(1)\nexport component")),
        )
        .unwrap();
    assert!(
        live.reload(&mut assets, &mut tree, surface, &mut store, &mut mount)
            .is_err()
    );
    assert!(live.banner_diagnostic().is_some());
    assert!(matches!(
        tree.text_content(label_node),
        Some(TextContent::Plain(text)) if text == "Before"
    ));

    let changed = assets
        .publish(LABEL, BevyAssetUpdate::Ready(AssetBytes::Static(AFTER)))
        .unwrap();
    assert!(live.watches(&changed));
    assert_eq!(
        live.reload(&mut assets, &mut tree, surface, &mut store, &mut mount)
            .unwrap(),
        ReloadOutcome::Applied
    );
    assert!(live.banner_diagnostic().is_none());
    assert_eq!(mount.root(), root);
    assert_eq!(tree.children(root)[1], label_node);
    assert!(matches!(
        tree.text_content(label_node),
        Some(TextContent::Plain(text)) if text == "After"
    ));
}
