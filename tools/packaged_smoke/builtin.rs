use std::path::Path;

use fret_core::{
    NodeId, NodeKind, UiAction, UiTree, layout::ViewportMetrics, semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    ColorScheme, DataStore, SurfaceEnvironment,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        PackageRoots, load_blueprint,
    },
    frame::SurfaceFrameInput,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_grid::{Cell, DATA_GRID_TAG, GridItem, GridMounts, GridSection, RowKey};
use fret_host::session::HostedSurface;
use fret_table::{ColumnDef, DATA_TABLE_TAG, Row, Tables};
use fret_ui_assets::BuiltinAssetProvider;

const SOURCE: &[u8] = br#"
import "@fret-ui/app/index.fret" as=app
import "@fret-ui/studio/gallery.fret" as=studio
import "@fret-ui/icons/index.fret" as=icons
theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret" as=app
    import "@fret-ui/studio/themes/dark.fret" as=studio
}
extern settings_open bool
extern row_height float
extern tile_width float
template Root {
    box width=960 height=640 flex-direction=column {
        box id=icon-holder { use "icons::Icon" path=$icons::icon.settings size=16; }
        use "studio::InspectorSection" id=settings-section label="Studio settings" default_expanded=#true {
            slot default {
                use "app::Dialog" id=settings open="{settings_open}" title="Settings" on_open="settings.open" {
                    slot body { text "Settings body"; }
                }
            }
        }
        use "app::DataTable" row_height="{row_height}"
        use "app::DataGrid" tile_width="{tile_width}"
        use "studio::Gallery" id=studio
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

fn step(
    surface: &mut HostedSurface,
    input: SurfaceFrameInput,
    text: &mut TextLayoutCache,
    mount: &mut MountedBlueprint,
    tables: &mut Tables,
    grids: &mut GridMounts,
) {
    surface
        .step_with_mount_deltas(input, text, [mount], |tree, store, mount, delta| {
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
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.key("settings_open");
    let row_height = store.key("row_height");
    let tile_width = store.key("tile_width");
    assert!(store.set_typed(open, false));
    assert!(store.set_typed(row_height, 24.0_f64));
    assert!(store.set_typed(tile_width, 72.0_f64));
    let viewport = ViewportMetrics::new([960., 640.]);
    let mut environment = SurfaceEnvironment::new(viewport, 1., 1.);
    environment.color_scheme = Some(ColorScheme::Dark);
    let tags: Vec<_> = fret_base::control_tags_with(fret_widgets::WIDGET_TAGS)
        .chain([DATA_TABLE_TAG, DATA_GRID_TAG])
        .collect();
    let module = blueprint.compile(&tags).unwrap();
    let mut mount = module
        .mount(
            &mut tree,
            &mut store,
            "Root",
            MountOptions {
                track_changes: true,
                environment: EnvironmentScope::Initial(environment),
                ..MountOptions::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let mut surface = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    let input = SurfaceFrameInput::new(root, viewport, 1., 0.);
    let mut tables = Tables::default();
    let mut grids = GridMounts::default();
    step(
        &mut surface,
        input,
        &mut text,
        &mut mount,
        &mut tables,
        &mut grids,
    );

    let keyed = |key| {
        find(&surface.tree, root, key, |node| {
            surface.tree.key(node) == Some(key)
        })
    };
    let studio = keyed("studio-gallery");
    assert_eq!(mount.part(studio), Some("workspace"));
    let icon = surface.tree.children(keyed("icon-holder"))[0];
    assert!(
        matches!(surface.tree.kind(icon), Some(NodeKind::Icon(icon)) if !icon.paths().is_empty())
    );
    let trigger = keyed("dialog-trigger");
    assert!(surface.tree.activate_semantic(root, trigger));
    let settings_open = surface.tree.drain_actions().any(|action| matches!(action,
        UiAction::Trigger { action, .. } if surface.store.action_interner().resolve(action) == Some("settings.open")
    ));
    assert!(settings_open);
    assert!(surface.store.set_typed(open, true));
    step(
        &mut surface,
        input,
        &mut text,
        &mut mount,
        &mut tables,
        &mut grids,
    );
    let dialog = find(&surface.tree, root, "dialog-panel", |node| {
        surface.tree.key(node) == Some("dialog-panel")
    });
    assert_eq!(surface.tree.layer_surface(dialog), Some(root));
    assert_eq!(
        surface.tree.semantic_node(dialog).unwrap().role,
        SemanticsRole::Dialog
    );

    let table = find(&surface.tree, root, "data_table", |node| {
        mount.tag(node) == Some(DATA_TABLE_TAG.tag)
    });
    let grid = find(&surface.tree, root, "data_grid", |node| {
        mount.tag(node) == Some(DATA_GRID_TAG.tag)
    });
    let controller = &mut tables.get_mut(table).unwrap().table;
    assert_eq!(controller.row_height(), 24.);
    controller
        .set_columns(vec![ColumnDef::new(RowKey::from("name"), 160.)])
        .unwrap();
    controller
        .set_rows(vec![Row::new(RowKey::from("settings"))])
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
    assert!(surface.store.set_typed(row_height, 30.0));
    assert!(surface.store.set_typed(tile_width, 96.0));
    step(
        &mut surface,
        input,
        &mut text,
        &mut mount,
        &mut tables,
        &mut grids,
    );
    assert_eq!(tables.get(table).unwrap().table.row_height(), 30.);
    let tiles = grids.get(grid).unwrap();
    assert_eq!(tiles.lanes(), 3);
    assert!(tiles.item_at(Cell::new(0, 0)).is_some());
    println!("Packaged builtin smoke passed");
}
