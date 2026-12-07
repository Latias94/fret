#![forbid(unsafe_code)]

use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use fret_core::{
    NodeId, NodeKind, UiAction, UiTree, layout::ViewportMetrics, semantics::SemanticsRole,
};
use fret_data::{
    ColorScheme, DataStore, SurfaceEnvironment, UiValue,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        PackageRoots, load_blueprint,
    },
    patch::{EnvironmentScope, MountOptions},
};
use fret_grid::{Cell, DATA_GRID_TAG, GridItem, GridMounts, GridSection, RowKey};
use fret_table::{ColumnDef, DATA_TABLE_TAG, Row, Tables};
use fret_test::FretTester;
use fret_ui_assets::BuiltinAssetProvider;

const SOURCE: &[u8] = br#"@fret(1)
import "@fret-ui/app/index.fret" as app
import "@fret-ui/studio/index.fret" as studio
import "@fret-ui/studio/gallery.fret" as gallery
import "@fret-ui/icons/index.fret" as icons
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/studio/themes/dark.fret" as studio
}
extern readonly settings_open: Bool? = "settings_open"
extern readonly row_height: Int? = "row_height"
extern readonly tile_width: Int? = "tile_width"
action settings_open_action() = "settings.open"
action settings_close_action() = "settings.close"
template Root {
    col @theme(apply: "dark") {
        width: 960
        height: 640
        box &icon_holder {
            key: "icon_holder"
            icons::Icon(path: $(icons::icon.settings), size: 16)
        }
        studio::InspectorSection(label: "Studio settings", default_expanded: true) {
            slot default {
                app::Dialog(open: settings_open ?? false, title: "Settings", request_open: true) {
                    on open => emit settings_open_action()
                    on close => emit settings_close_action()
                    slot body { text("Settings body") }
                }
            }
        }
        app::DataTable(row_height: row_height ?? 24)
        app::DataGrid(tile_width: tile_width ?? 72)
        gallery::Gallery
    }
}
"#;

fn find(tree: &UiTree, root: NodeId, name: &str, predicate: impl Fn(NodeId) -> bool) -> NodeId {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if predicate(node) {
            return node;
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    panic!("expected {name} in packaged UI");
}

fn step(surface: &mut FretTester, tables: &mut Tables, grids: &mut GridMounts) {
    surface
        .pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
            assert!(
                grids
                    .apply_delta(tree, store, Some(mount), delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
}

fn main() {
    assert!(!Path::new("registries").exists());
    let mut memory = MemoryAssetProvider::new(PackageRoots::new());
    memory
        .insert("main.fret", AssetBytes::Static(SOURCE))
        .unwrap();
    let mut provider = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let uri = provider.package_roots().resolve("main.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
        panic!("built-in assets should be available synchronously");
    };
    let mut store = DataStore::new();
    let open = store.key("settings_open");
    let row_height = store.key("row_height");
    let tile_width = store.key("tile_width");
    let dock_tabs = store.path("gallery.dock_tabs");
    assert!(store.set_typed(open, false));
    assert!(store.set_typed(row_height, 24_i64));
    assert!(store.set_typed(tile_width, 72_i64));
    let scene_tab = UiValue::Object(Arc::new(BTreeMap::from([
        ("id".into(), UiValue::from("scene")),
        ("label".into(), UiValue::from("Scene")),
    ])));
    assert!(store.set(dock_tabs, UiValue::List([scene_tab].into())));
    let viewport = ViewportMetrics::new([960., 640.]);
    let mut environment = SurfaceEnvironment::new(viewport, 1., 1.);
    environment.color_scheme = Some(ColorScheme::Dark);
    let tags: Vec<_> = fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain([DATA_TABLE_TAG, DATA_GRID_TAG])
        .collect();
    let mut surface = FretTester::mount_with_options(
        blueprint,
        "Root",
        (960., 640.),
        &tags,
        store,
        MountOptions {
            track_changes: true,
            environment: EnvironmentScope::Initial(environment),
            ..MountOptions::default()
        },
    )
    .unwrap();
    let root = surface.root();
    let mut tables = Tables::default();
    let mut grids = GridMounts::default();
    step(&mut surface, &mut tables, &mut grids);

    let keyed = |key| {
        find(&surface.tree, root, key, |node| {
            surface.tree.key(node) == Some(key)
        })
    };
    let studio = keyed("studio_gallery");
    assert_eq!(surface.mounted().unwrap().part(studio), Some("workspace"));
    let icon = surface.tree.children(keyed("icon_holder"))[0];
    assert!(
        matches!(surface.tree.kind(icon), Some(NodeKind::Icon(icon)) if !icon.paths().is_empty())
    );
    let trigger = keyed("dialog_trigger");
    assert!(surface.tree.activate_semantic(root, trigger));
    let settings_open = surface.take_output().actions.into_iter().any(|action| matches!(action,
        UiAction::Trigger { action, .. } if surface.store.action_interner().resolve(action) == Some("settings.open")
    ));
    assert!(settings_open);
    assert!(surface.store.set_typed(open, true));
    step(&mut surface, &mut tables, &mut grids);
    let dialog = find(&surface.tree, root, "dialog_panel", |node| {
        surface.tree.key(node) == Some("dialog_panel")
    });
    assert_eq!(surface.tree.layer_surface(dialog), Some(root));
    assert_eq!(
        surface.tree.semantic_node(dialog).unwrap().role,
        SemanticsRole::Dialog
    );

    let table = find(&surface.tree, root, "data_table", |node| {
        surface.mounted().unwrap().tag(node) == Some(DATA_TABLE_TAG.tag)
    });
    let grid = find(&surface.tree, root, "data_grid", |node| {
        surface.mounted().unwrap().tag(node) == Some(DATA_GRID_TAG.tag)
    });
    let controller = &mut tables.get_mut(table).unwrap().table;
    assert_eq!(controller.row_height(), 24.);
    controller
        .set_columns(vec![ColumnDef::new("name", 160.)])
        .unwrap();
    controller
        .set_rows(vec![Row::new("settings")])
        .unwrap();
    let tiles = grids.get_mut(grid).unwrap();
    tiles
        .set_sections(vec![GridSection {
            category: None,
            items: vec![GridItem {
                key: RowKey::from("gear"),
                value: "Settings".into(),
            }],
        }])
        .unwrap();
    assert!(tiles.item_at(Cell::new(0, 0)).is_some());
    tiles.set_viewport([288., 108.]).unwrap();
    assert_eq!(tiles.lanes(), 4);
    assert!(surface.store.set_typed(row_height, 30_i64));
    assert!(surface.store.set_typed(tile_width, 96_i64));
    step(&mut surface, &mut tables, &mut grids);
    assert_eq!(tables.get(table).unwrap().table.row_height(), 30.);
    let tiles = grids.get(grid).unwrap();
    assert_eq!(tiles.lanes(), 3);
    assert!(tiles.item_at(Cell::new(0, 0)).is_some());
    println!("Packaged builtin smoke passed");
}
