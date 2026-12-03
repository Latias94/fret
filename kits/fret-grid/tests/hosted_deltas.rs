#![cfg(not(target_arch = "wasm32"))]

use fret_core::{NodeId, UiTree, layout::ViewportMetrics, text::TextLayoutCache};
use fret_data::{
    BlueprintError, DataStore,
    frame::SurfaceFrameInput,
    parse_blueprint,
    patch::{MountDelta, MountOptions, MountedBlueprint},
};
use fret_grid::{DATA_GRID_TAG, GridMounts};
use fret_host::{HostApp, SurfaceId, UiSurfaceRuntime, session::HostedSurface};
use fret_table::{DATA_TABLE_TAG, Tables};

#[derive(Default)]
struct Controllers {
    tables: Tables,
    grids: GridMounts,
}

impl Controllers {
    fn apply(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: Option<&MountedBlueprint>,
        delta: &MountDelta,
    ) {
        self.tables
            .apply_delta(tree, store, mount, delta, |_, _| {});
        assert!(
            self.grids
                .apply_delta(tree, store, mount, delta, |_, _| {})
                .is_empty()
        );
    }
}

struct App {
    mount: MountedBlueprint,
    kits: Controllers,
}

impl HostApp for App {
    fn flush_surface_mounts(
        &mut self,
        id: SurfaceId,
        runtime: &mut UiSurfaceRuntime<'_>,
    ) -> Result<(), BlueprintError> {
        assert_eq!(id, SurfaceId::ROOT);
        runtime.flush_with_mount_deltas([&mut self.mount], |tree, store, mount, delta| {
            self.kits.apply(tree, store, Some(mount), delta);
        })
    }
}

#[test]
fn hosted_surface_routes_the_same_delta_to_tables_and_grids() {
    let blueprint = parse_blueprint(r#"
        template Main {
            if "visible" {
                data_table id=table row-height="{height}" width=120 height=60
                data_grid id=grid tile-width=24 tile-height=24 overscan="{overscan}" width=120 height=60
            }
        }
    "#).unwrap();
    let module = blueprint.compile(&[DATA_TABLE_TAG, DATA_GRID_TAG]).unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let visible = store.key("visible");
    let height = store.key("height");
    let overscan = store.key("overscan");
    assert!(store.set_typed(visible, true));
    assert!(store.set_typed(height, 22_i64));
    assert!(store.set_typed(overscan, 2_i64));
    let mut mount = module
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let (table, grid) = (tree.children(root)[0], tree.children(root)[1]);
    let mut surface = HostedSurface::new(tree, store, Default::default(), root);
    let mut text = TextLayoutCache::new();
    let input = SurfaceFrameInput::new(
        NodeId::default(),
        ViewportMetrics::new([320., 180.]),
        1.,
        0.,
    );

    let mut kits = Controllers::default();
    surface
        .flush_with_mount_deltas(&mut text, [&mut mount], |tree, store, mount, delta| {
            kits.apply(tree, store, Some(mount), delta)
        })
        .unwrap();
    assert_eq!(kits.tables.get(table).unwrap().table.row_height(), 22.);
    assert_eq!(kits.grids.get(grid).unwrap().options().overscan, 2);

    assert!(surface.store.set_typed(height, 36));
    assert!(surface.store.set_typed(overscan, 4));
    surface
        .step_with_mount_deltas(
            input,
            &mut text,
            [&mut mount],
            |tree, store, mount, delta| kits.apply(tree, store, Some(mount), delta),
        )
        .unwrap();
    assert_eq!(kits.tables.get(table).unwrap().table.row_height(), 36.);
    assert_eq!(kits.grids.get(grid).unwrap().options().overscan, 4);

    let mut app = App { mount, kits };
    assert!(surface.store.set_typed(visible, false));
    surface
        .step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
        .unwrap();
    assert!(app.kits.tables.get(table).is_none());
    assert!(app.kits.grids.get(grid).is_none());

    assert!(surface.store.set_typed(visible, true));
    surface
        .step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
        .unwrap();
    let (table, grid) = (
        surface.tree.children(root)[0],
        surface.tree.children(root)[1],
    );
    assert!(app.kits.tables.get(table).is_some());
    assert!(app.kits.grids.get(grid).is_some());
    let delta = app.mount.unmount(&mut surface.tree, &mut surface.store);
    app.kits
        .apply(&mut surface.tree, &surface.store, None, &delta);
    assert!(app.kits.tables.get(table).is_none());
    assert!(app.kits.grids.get(grid).is_none());
}

#[test]
fn table_row_height_catches_up_when_a_later_mount_reveals_its_host_slot() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let display = store.path("display");
    let height = store.key::<i64>("height");
    assert!(store.set(display, "flex".into()));
    assert!(store.set_typed(height, 22));
    let mut parent =
        parse_blueprint(r#"template Parent { host_slot id=table display="{display}"; }"#)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Parent", MountOptions::default())
            .unwrap();
    let mut child = parse_blueprint(
        r#"template Child { data_table id=rows row-height="{height}" width=120 height=60; }"#,
    )
    .unwrap()
    .compile(&[DATA_TABLE_TAG])
    .unwrap()
    .mount(
        &mut tree,
        &mut store,
        "Child",
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let table = tree.children(child.root())[0];
    tree.append_child(parent.host_slot("table").unwrap(), child.root())
        .unwrap();
    let mut surface = HostedSurface::new(tree, store, Default::default(), parent.root());
    let mut text = TextLayoutCache::new();
    let input = SurfaceFrameInput::new(surface.root, ViewportMetrics::new([320., 180.]), 1., 0.);
    let mut tables = Tables::default();
    let mut step = |surface: &mut HostedSurface| {
        surface
            .step_with_mount_deltas(
                input,
                &mut text,
                [&mut child, &mut parent],
                |tree, store, mount, delta| {
                    tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
                },
            )
            .unwrap();
        tables.get(table).unwrap().table.row_height()
    };
    assert_eq!(step(&mut surface), 22.);
    assert!(surface.store.set(display, "none".into()));
    assert_eq!(step(&mut surface), 22.);

    assert!(surface.store.set_typed(height, 36));
    assert_eq!(step(&mut surface), 22.);
    assert!(surface.store.set(display, "flex".into()));
    assert_eq!(step(&mut surface), 36.);
}
