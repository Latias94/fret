#![forbid(unsafe_code)]

use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use fret_core::{NodeKind, UiTree};
use fret_data::{
    DataStore,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, CompositeAssetProvider, LoadOutcome, load_blueprint,
    },
    patch::MountOptions,
};
use fret_host::hot_reload::{FsAssetProvider, LiveBlueprint, ReloadOutcome};
use fret_ui_assets::BuiltinAssetProvider;

fn main() {
    assert!(!Path::new("registries").exists());
    let root = Path::new("overlay");
    let app = root.join("app");
    fs::create_dir_all(app.join("src/components")).unwrap();
    fs::write(
        app.join("src/main.fret"),
        r#"@fret(1)

import { comfortable } from "./themes/comfortable.fret"
import { Button } from "./components/button.fret"

export component Main() {
    Button &button @theme(apply: comfortable)
}
"#,
    )
    .unwrap();
    let mut disk = FsAssetProvider::new(root).unwrap();
    disk.mount_package("@fret_ui/app", &app).unwrap();
    let mut provider = CompositeAssetProvider::new(disk, BuiltinAssetProvider::new()).unwrap();
    let uri = provider
        .package_roots()
        .resolve("@fret_ui/app/src/main.fret")
        .unwrap();
    let button = provider
        .package_roots()
        .resolve("@fret_ui/app/src/components/button.fret")
        .unwrap();
    let theme = provider
        .package_roots()
        .resolve("@fret_ui/app/src/themes/comfortable.fret")
        .unwrap();
    let index = "@fret_ui/app/src/index.fret";
    assert!(matches!(
        provider.fetch(index),
        AssetStatus::Ready {
            bytes: AssetBytes::Static(_),
            ..
        }
    ));
    let file = app.join("src/components/button.fret");
    let definition = |text: &str| {
        format!(
            r#"@fret(1)

export component Button() {{
    text &live_caption("{text}")
}}
"#
        )
    };
    fs::write(&file, definition("Initial")).unwrap();
    let LoadOutcome::Ready(source) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("expected available assets");
    };
    let mut reload = LiveBlueprint::new(uri, &source);
    assert!(reload.watches(&button));
    assert!(reload.watches(&theme));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tags: Vec<_> = fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain([fret_table::DATA_TABLE_TAG, fret_grid::DATA_GRID_TAG])
        .collect();
    let mut mount = source
        .compile(&tags)
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let surface = mount.root();
    let node = tree.children(surface)[0];
    assert!(matches!(tree.kind(node), Some(NodeKind::Text(text)) if text.as_str() == "Initial"));

    let replacement = file.with_extension("tmp");
    fs::write(&replacement, definition("Reloaded")).unwrap();
    fs::rename(&replacement, &file).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let changes = provider.primary_mut().poll_changes();
        assert!(
            changes.errors.is_empty(),
            "watcher errors: {:?}",
            changes.errors
        );
        if changes.changed.contains(&button) {
            let outcome = reload
                .reload(&mut provider, &mut tree, surface, &mut store, &mut mount)
                .unwrap();
            if outcome == ReloadOutcome::Applied {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the provider never reloaded the imported override"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(tree.children(surface), &[node]);
    assert!(matches!(tree.kind(node), Some(NodeKind::Text(text)) if text.as_str() == "Reloaded"));
    assert!(matches!(
        provider.fetch(index),
        AssetStatus::Ready {
            bytes: AssetBytes::Static(_),
            ..
        }
    ));
    println!("Packaged filesystem overlay smoke passed");
}
