//! Public asset provider and retained source reload coverage.

use fret_bevy::{BevyAssetProvider, BevyAssetUpdate};
use fret_core::{NodeKind, NodeStyle, UiTree, text::TextContent};
use fret_data::{
    DataStore,
    asset::{AssetBytes, LoadOutcome, load_blueprint},
    hot_reload::{LiveBlueprint, ReloadOutcome},
    patch::mount_blueprint,
};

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
