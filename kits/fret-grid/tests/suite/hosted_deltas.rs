use fret_base::{BaseRuntime, UiSurfaceRuntime};
use fret_core::{UiTree, layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountDelta, MountOptions, MountedBlueprint},
};
use fret_grid::{DATA_GRID_TAG, GridMounts};
use fret_render::DrawList;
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

#[derive(Default)]
struct FrameState {
    controls: BaseRuntime,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    draw_list: DrawList,
}

impl FrameState {
    fn runtime<'a>(
        &'a mut self,
        tree: &'a mut UiTree,
        store: &'a mut DataStore,
    ) -> UiSurfaceRuntime<'a> {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree,
                store,
                text: &mut self.text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.draw_list,
            },
            &mut self.controls,
        )
    }
}

#[test]
fn surface_routes_the_same_delta_to_tables_and_grids() {
    let blueprint = parse_blueprint(
        r#"@fret(1)

extern readonly visible: Bool
extern readonly height: Int
extern readonly overscan: Int

component TableViewport() wraps headless::DataTable {
    scroll_view(key: "table", row_height: height * 1px, w: 120px, h: 60px, axis: .y)
}
component GridViewport() wraps headless::DataGrid {
    scroll_view(tile_width: 24px, tile_height: 24px, overscan: overscan, w: 120px, h: 60px, axis: .y)
}
export component Main() {
    if visible {
        TableViewport &table()
        GridViewport &grid()
    }
}
"#,
    )
    .unwrap();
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
    let mut frame = FrameState::default();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([320., 180.]), 1., 0.);
    let mut kits = Controllers::default();
    let receive =
        |tree: &mut UiTree, store: &DataStore, mount: &MountedBlueprint, delta: &MountDelta| {
            kits.apply(tree, store, Some(mount), delta);
        };
    frame
        .runtime(&mut tree, &mut store)
        .flush_with_mount_deltas([&mut mount], receive)
        .unwrap();
    assert_eq!(kits.tables.get(table).unwrap().table.row_height(), 22.);
    assert_eq!(kits.grids.get(grid).unwrap().options().overscan, 2);

    let mut step = |tree: &mut UiTree, store: &mut DataStore, kits: &mut Controllers| {
        frame
            .runtime(tree, store)
            .step_with_mount_deltas(input, [&mut mount], |tree, store, mount, delta| {
                kits.apply(tree, store, Some(mount), delta);
            })
            .unwrap();
    };
    assert!(store.set_typed(height, 36));
    assert!(store.set_typed(overscan, 4));
    step(&mut tree, &mut store, &mut kits);
    assert_eq!(kits.tables.get(table).unwrap().table.row_height(), 36.);
    assert_eq!(kits.grids.get(grid).unwrap().options().overscan, 4);

    assert!(store.set_typed(visible, false));
    step(&mut tree, &mut store, &mut kits);
    assert!(kits.tables.get(table).is_none());
    assert!(kits.grids.get(grid).is_none());

    assert!(store.set_typed(visible, true));
    step(&mut tree, &mut store, &mut kits);
    let (table, grid) = (tree.children(root)[0], tree.children(root)[1]);
    assert!(kits.tables.get(table).is_some());
    assert!(kits.grids.get(grid).is_some());
    let delta = mount.unmount(&mut tree, &mut store);
    kits.apply(&mut tree, &store, None, &delta);
    assert!(kits.tables.get(table).is_none());
    assert!(kits.grids.get(grid).is_none());
}

#[test]
fn table_row_height_tracks_updates_across_host_slot_visibility() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let display = store.path("display");
    let height = store.key::<i64>("height");
    assert!(store.set(display, true.into()));
    assert!(store.set_typed(height, 22));
    let mut parent = parse_blueprint(
        r#"@fret(1)

extern readonly show_table: Bool = "display"
export component Parent() {
    host_slot &table(key: "table", display: show_table ? .auto : .none)
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Parent", MountOptions::default())
    .unwrap();
    let mut child = parse_blueprint(
        r#"@fret(1)

extern readonly height: Int
component TableViewport() wraps headless::DataTable {
    scroll_view(row_height: height * 1px, w: 120px, h: 60px, axis: .y)
}
export component Child() {
    TableViewport &rows()
}
"#,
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
    let mut frame = FrameState::default();
    let input = SurfaceFrameInput::new(parent.root(), ViewportMetrics::new([320., 180.]), 1., 0.);
    let mut tables = Tables::default();
    let mut step = |store: &mut DataStore| {
        frame
            .runtime(&mut tree, store)
            .step_with_mount_deltas(
                input,
                [&mut child, &mut parent],
                |tree, store, mount, delta| {
                    tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
                },
            )
            .unwrap();
        tables.get(table).unwrap().table.row_height()
    };
    assert_eq!(step(&mut store), 22.);
    assert!(store.set(display, false.into()));
    assert_eq!(step(&mut store), 22.);

    assert!(store.set_typed(height, 36));
    assert_eq!(step(&mut store), 36.);
    assert!(store.set(display, true.into()));
    assert_eq!(step(&mut store), 36.);
}
