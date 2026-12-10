#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

use std::{collections::HashMap, sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler, common_filter};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, NodeId as AccessId, Role, TreeId, TreeUpdate},
};
use fret_base::{CONTROL_TAGS, TreeRow, TreeViewSkin};
use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId,
    SeatId, UiAction, UiValue, input::PointerPhase, semantics::SemanticsFlags,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::MountOptions,
};
use fret_grid::{
    Cell, DATA_GRID_TAG, Grid, GridItem, GridLayout, GridMounts, GridSection, GridSlot, RowKey,
};
use fret_table::{
    CellKey, ColumnDef, DATA_TABLE_TAG, Row, SelectionMode, SortColumn, SortDirection,
    TableNodeChange, TableRowKey, Tables, WindowRequest,
};
use fret_test::{FretTester, ddmin};
use fret_ui_assets::BuiltinAssetProvider;

fn mount(source: &'static str) -> FretTester {
    mount_with_store(source, DataStore::new())
}

fn mount_with_store(source: &'static str, store: DataStore) -> FretTester {
    let name = "family6_fixture.fret";
    let mut memory = MemoryAssetProvider::default();
    memory
        .insert(name, AssetBytes::Static(source.as_bytes()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new(name).unwrap()).unwrap()
    else {
        panic!("embedded components must load synchronously");
    };
    let tags: Vec<_> = CONTROL_TAGS
        .iter()
        .copied()
        .chain([DATA_TABLE_TAG, DATA_GRID_TAG])
        .collect();
    FretTester::mount_with_options(
        blueprint,
        "Main",
        (320.0, 240.0),
        &tags,
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap()
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing fixture node {key}"))
}

fn key(code: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, Default::default()),
        repeat: false,
    }
}

#[cfg(feature = "registry-goldens")]
fn capture_skin(ui: &FretTester, name: &str) {
    use fret_test::golden::CpuGoldenRenderer;

    let Some(directory) = std::env::var_os("FRET_FAMILY6_CAPTURE_DIR") else {
        return;
    };
    let path = std::path::PathBuf::from(directory).join(format!("{name}.png"));
    CpuGoldenRenderer::default()
        .capture(ui)
        .unwrap()
        .assert_golden(&path)
        .unwrap();
}

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

struct Consumer {
    bridge: Accessibility,
    tree: Tree,
    text: TextLayoutCache,
}

impl Consumer {
    const TARGET: GraftTarget = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };

    fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut text = TextLayoutCache::new();
        let [update]: [TreeUpdate; 1] = bridge
            .update(&ui.tree, ui.root(), &mut text, Self::TARGET)
            .try_into()
            .unwrap();
        Self {
            bridge,
            tree: Tree::new(update, true),
            text,
        }
    }

    fn replay(&mut self, ui: &FretTester) {
        for update in self
            .bridge
            .update(&ui.tree, ui.root(), &mut self.text, Self::TARGET)
        {
            assert!(update.tree.is_none(), "expected an incremental update");
            self.tree
                .update_and_process_changes(update, &mut IgnoreChanges);
        }
    }

    fn get(&self, id: AccessId) -> Option<NodeRef<'_>> {
        self.tree.state().node_by_tree_local_id(id, TreeId::ROOT)
    }

    fn id(&self, node: NodeId) -> AccessId {
        self.bridge
            .published_id(node)
            .unwrap_or_else(|| panic!("unpublished AccessKit node {node:?}"))
    }

    fn node(&self, id: AccessId) -> NodeRef<'_> {
        self.get(id)
            .unwrap_or_else(|| panic!("missing AccessKit node {id:?}"))
    }

    fn action(&self, ui: &mut FretTester, id: AccessId, action: Action) -> ActionResult {
        self.bridge.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_node: id,
                target_tree: TreeId::ROOT,
                data: None,
            },
        )
    }
}

const TREE_SKINS: [(&str, &str, &str); 2] = [
    (
        r#"
        @fret(1)

        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/tree_outliner.fret"
        state selection: String = "scene"
        template Main {
            TreeOutliner(view_height: 120, selection_mode: "single", selection <=> selection) {
                root { width: 300px }
            }
        }
        "#,
        "TreeOutlinerRow",
        "row",
    ),
    (
        r#"
        @fret(1)

        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/workbench_outliner.fret"
        state search: String = ""
        template Main {
            WorkbenchOutliner(query <=> search) {
                root { width: 300px; height: 208px }
            }
        }
        "#,
        "WorkbenchOutlinerRow",
        "outline_row",
    ),
];

#[test]
fn tree_skins_keep_leaf_semantics_and_retire_collapsed_rows() {
    for (source, template, item_id) in TREE_SKINS {
        let mut ui = mount(source);
        let root = ui.root();
        let outline = keyed(&ui, "outline");
        let control = ui.base.control(outline).unwrap();
        ui.layout();
        ui.with_mount(|tree, store, base, mount| {
            base.set_tree_view_skin(
                tree,
                store,
                mount,
                control,
                TreeViewSkin::new(Arc::clone(mount.module()), template, 12).with_overscan(0),
            )
            .unwrap();
            let mut child = TreeRow::new("camera", "Camera");
            child.parent = Some("scene".into());
            base.set_tree_view_rows(
                tree,
                store,
                control,
                [
                    TreeRow::new("scene", "Scene"),
                    child,
                    TreeRow::new("light", "Light"),
                ],
            )
            .unwrap();
        })
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let row = |ui: &FretTester, key| ui.base.tree_view(control).unwrap().row_node(key);
        let folder = row(&ui, "scene").unwrap();
        assert_eq!(ui.tree.find_by_key(folder, item_id), Some(folder));
        assert!(ui.tree.set_focus_in(root, outline));

        let mut consumer = Consumer::new(&ui);
        let outline_id = consumer.id(outline);
        let folder_id = consumer.id(folder);
        let light_id = consumer.id(row(&ui, "light").unwrap_or_else(|| {
            panic!(
                "{template}: light is not mounted; outline {:?}; viewport {:?}",
                ui.tree.bounds(outline),
                ui.tree.scroll_viewport_rect(keyed(&ui, "rows"))
            )
        }));
        assert_eq!(consumer.node(outline_id).role(), Role::Tree);
        assert_eq!(consumer.node(folder_id).data().is_expanded(), Some(false));
        assert_eq!(consumer.node(light_id).data().is_expanded(), None);

        for code in [KeyCode::Home, KeyCode::Arrow(NavDirection::Right)] {
            assert!(ui.dispatch(key(code)).consumed);
            ui.pump(Duration::ZERO).unwrap();
        }
        consumer.replay(&ui);
        assert_eq!(consumer.node(folder_id).data().is_expanded(), Some(true));
        let camera = row(&ui, "camera").unwrap();
        let camera_id = consumer.id(camera);
        let leaf = consumer.node(camera_id);
        assert_eq!(leaf.role(), Role::TreeItem);
        assert_eq!(leaf.data().level(), Some(1));
        assert_eq!(leaf.data().is_expanded(), None);
        #[cfg(feature = "registry-goldens")]
        capture_skin(&ui, template);
        for action in [Action::Expand, Action::Collapse] {
            assert!(!leaf.data().supports_action(action));
        }

        assert!(
            ui.dispatch(key(KeyCode::Arrow(NavDirection::Right)))
                .consumed
        );
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(
            ui.tree.semantic_node(outline).unwrap().active_descendant,
            Some(camera)
        );
        let ActionResult::Widget(collapse) = consumer.action(&mut ui, folder_id, Action::Collapse)
        else {
            panic!("expanded tree item must deliver its Collapse action");
        };
        assert!(ui.run_semantic_action(collapse));
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        assert_eq!(consumer.node(folder_id).data().is_expanded(), Some(false));
        assert!(consumer.get(camera_id).is_none());
        assert_eq!(consumer.node(light_id).data().is_expanded(), None);

        let ActionResult::Widget(expand) = consumer.action(&mut ui, folder_id, Action::Expand)
        else {
            panic!("collapsed tree item must deliver its Expand action");
        };
        assert!(ui.run_semantic_action(expand));
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        let fresh_camera = consumer.id(row(&ui, "camera").unwrap());
        assert_ne!(fresh_camera, camera_id);
        assert_eq!(consumer.node(fresh_camera).data().is_expanded(), None);
    }
}

const TABLE_SKINS: [(&str, &str, &str, &str); 2] = [
    (
        r#"
        @fret(1)

        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/data_table.fret"
        extern headings: List<DataTableColumn>
        template Main {
            DataTable(label: "Files", viewport_height: 90, columns: headings) {
                root { width: 300px }
            }
        }
        "#,
        "data_table",
        "data_table_columns",
        "data_table_viewport",
    ),
    (
        r#"
        @fret(1)

        template Main {
            box &sheet {
                key: "sheet"
                role: "table"
                aria-label: "Files"
                width: 300px
                bg: #f4f4f6
                flex-direction: "column"
                text {
                    value: "File inventory"
                    height: 24px
                }
                box &fixed_header @part(columns) {
                    key: "fixed_header"
                    role: "row"
                    height: 26px
                    box {
                        role: "box"
                        box &name {
                            key: "name"
                            role: "columnheader"
                            aria-label: "Name"
                            width: 100px
                            text {
                                value: "N"
                            }
                        }
                    }
                    box {
                        role: "box"
                        box &rank {
                            key: "rank"
                            role: "columnheader"
                            aria-label: "Rank"
                            width: 100px
                            text {
                                value: "R"
                            }
                        }
                    }
                }
                data_table &body {
                    key: "body"
                    role: "box"
                    height: 90px
                    row-height: 30
                    clip-children: true
                }
            }
        }
        "#,
        "sheet",
        "fixed_header",
        "body",
    ),
];

fn mount_table(source: &'static str) -> FretTester {
    let mut store = DataStore::new();
    let headings = store.path("headings");
    assert!(
        store.set(
            headings,
            UiValue::List(
                [("name", "Name"), ("rank", "Rank")]
                    .into_iter()
                    .map(|(key, label)| {
                        UiValue::Object(Arc::new(
                            [("id".into(), key.into()), ("label".into(), label.into())].into(),
                        ))
                    })
                    .collect()
            )
        )
    );
    mount_with_store(source, store)
}

fn bind_table_cell(tree: &mut fret_core::UiTree, change: TableNodeChange<'_>) {
    if let TableNodeChange::Cell(fret_table::PoolChange::Bind { key, node, .. }) = change {
        let row = key.row.as_str();
        let label = if key.column == "name" {
            row
        } else {
            match row {
                "alpha" => "1",
                "gamma" => "2",
                "beta" => "3",
                _ => "4",
            }
        };
        tree.node_mut(node).unwrap().set_text(label).unwrap();
    }
}

fn assert_row_order(consumer: &Consumer, table: AccessId, rows: &[(AccessId, usize)]) {
    let actual: Vec<_> = consumer
        .node(table)
        .filtered_children(&common_filter)
        .filter(|node| node.role() == Role::Row)
        .map(|node| (node.locate().0, node.data().row_index().unwrap()))
        .collect();
    assert_eq!(actual, rows);
}

#[test]
fn table_skins_replay_fixed_headers_selected_cells_and_sorted_rows() {
    for (source, table_key, header_key, viewport_key) in TABLE_SKINS {
        let mut ui = mount_table(source);
        let mut tables = Tables::default();
        ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
        })
        .unwrap();
        let header = keyed(&ui, header_key);
        let viewport = keyed(&ui, viewport_key);
        let table = tables.get_mut(viewport).unwrap();
        table
            .table
            .set_selection_mode(SelectionMode::Single, SelectionMode::Multiple);
        table
            .table
            .set_columns(
                ["name", "rank"]
                    .map(|key| ColumnDef::new(key, 100.0))
                    .into(),
            )
            .unwrap();
        table
            .table
            .set_rows(
                [("alpha", 1), ("beta", 3), ("gamma", 2), ("delta", 4)]
                    .map(|(key, rank)| {
                        let mut row = Row::new(key);
                        row.cells.insert("rank".into(), UiValue::I64(rank));
                        row
                    })
                    .into(),
            )
            .unwrap();
        let root = ui.root();
        let request = WindowRequest {
            viewport: [300.0, 90.0],
            ..Default::default()
        };
        let window = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();

        let mut consumer = Consumer::new(&ui);
        let table_id = consumer.id(keyed(&ui, table_key));
        let header_id = consumer.id(header);
        let [alpha, beta, gamma] = ["alpha", "beta", "gamma"]
            .map(|key| table.row_node(&TableRowKey::Data(key.into())).unwrap());
        let [alpha_id, beta_id, gamma_id] = [alpha, beta, gamma].map(|node| consumer.id(node));
        let rank_cell = CellKey {
            row: "beta".into(),
            column: "rank".into(),
        };
        let rank_id = consumer.id(table.cell_node(&rank_cell).unwrap());
        let data = consumer.node(table_id);
        assert_eq!(data.role(), Role::Table);
        assert_eq!(data.data().row_count(), Some(5));
        assert!(
            consumer
                .node(alpha_id)
                .data()
                .supports_action(Action::Click)
        );
        assert_row_order(
            &consumer,
            table_id,
            &[(header_id, 0), (alpha_id, 1), (beta_id, 2), (gamma_id, 3)],
        );
        let headers: Vec<_> = consumer
            .node(header_id)
            .filtered_children(&common_filter)
            .map(|node| (node.role(), node.data().column_index()))
            .collect();
        assert_eq!(
            headers,
            [(Role::ColumnHeader, Some(0)), (Role::ColumnHeader, Some(1))]
        );

        assert!(ui.tree.set_focus_in(root, beta));
        assert!(table.handle_row_key(&mut ui.tree, &window, &key(KeyCode::Enter)));
        assert!(table.table.select_cell("beta", "rank", false, false));
        table.table.set_sort(vec![SortColumn {
            column: "rank".into(),
            direction: SortDirection::Ascending,
        }]);
        let window = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        assert_row_order(
            &consumer,
            table_id,
            &[(header_id, 0), (alpha_id, 1), (gamma_id, 2), (beta_id, 3)],
        );
        assert_eq!(consumer.node(beta_id).data().is_selected(), Some(true));
        let rank = consumer.node(rank_id);
        assert_eq!(rank.role(), Role::Cell);
        assert_eq!(rank.data().column_index(), Some(1));
        assert_eq!(rank.data().is_selected(), Some(true));
        let name_header = consumer.id(keyed(&ui, "name"));
        let rank_header = consumer.id(keyed(&ui, "rank"));
        #[cfg(feature = "registry-goldens")]
        capture_skin(&ui, table_key);

        let window = table.table.window(WindowRequest {
            scroll: [0.0, 30.0],
            ..request
        });
        table
            .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        let delta = table.row_node(&TableRowKey::Data("delta".into())).unwrap();
        let delta_id = consumer.id(delta);
        assert_row_order(
            &consumer,
            table_id,
            &[(header_id, 0), (gamma_id, 2), (beta_id, 3), (delta_id, 4)],
        );
        assert!(consumer.get(alpha_id).is_none());
        assert!(table.table.move_column("rank", 0));
        let request = WindowRequest {
            scroll: [0.0, 30.0],
            ..request
        };
        let moved = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &moved, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        let headers = |consumer: &Consumer| {
            consumer
                .node(header_id)
                .filtered_children(&common_filter)
                .map(|node| (node.locate().0, node.data().column_index()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            headers(&consumer),
            [(rank_header, Some(0)), (name_header, Some(1))]
        );
        #[cfg(feature = "registry-goldens")]
        capture_skin(&ui, &format!("{table_key}-moved-header"));
        assert!(table.table.set_column_visible("rank", false));
        let hidden = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &hidden, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        consumer.replay(&ui);
        assert_eq!(headers(&consumer), [(name_header, Some(0))]);
        #[cfg(feature = "registry-goldens")]
        capture_skin(&ui, &format!("{table_key}-hidden-header"));
        assert_eq!(
            consumer.action(&mut ui, alpha_id, Action::Click),
            ActionResult::Ignored
        );
    }
}

const GRID_SKINS: [(&str, &str); 2] = [
    (
        r#"
        @fret(1)

        import "@fret-ui/app/themes/light.fret"
        import "@fret-ui/app/components/data_grid.fret"
        template Main {
            DataGrid(viewport_height: 72, tile_width: 42, tile_height: 24) {
                root { width: 300px }
                slot header {
                    text {
                        value: "Assets"
                    }
                }
            }
        }
        "#,
        "data_grid_viewport",
    ),
    (
        r#"
        @fret(1)

        import "@fret-ui/studio/themes/light.fret"
        import "@fret-ui/studio/components/asset_grid.fret"
        template Main {
            AssetGrid(view_height: 72, tile_width: 42, tile_height: 24) {
                root { width: 300px }
            }
        }
        "#,
        "grid",
    ),
];

fn mount_grid(source: &'static str, key: &str) -> (FretTester, NodeId, GridMounts) {
    let mut ui = mount(source);
    let mut grids = GridMounts::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        assert!(
            grids
                .apply_delta(tree, store, Some(mount), delta, |_, _| {})
                .is_empty()
        );
    })
    .unwrap();
    let viewport = keyed(&ui, key);
    let bounds = ui.tree.bounds(viewport).unwrap();
    let grid = grids.get_mut(viewport).unwrap();
    grid.set_viewport([f64::from(bounds.width), f64::from(bounds.height)])
        .unwrap();
    let mut options = grid.options();
    options.overscan = 0;
    grid.set_options(options);
    (ui, viewport, grids)
}

fn item(key: &'static str) -> GridItem {
    GridItem {
        key: key.into(),
        value: key.into(),
    }
}

fn sync_grid(ui: &mut FretTester, grid: &mut Grid, viewport: NodeId) {
    grid.sync_nodes(&mut ui.tree, viewport, &[], |tree, change| {
        if let fret_grid::PoolChange::Bind {
            key: GridSlot::Item(key),
            node,
            ..
        } = change
        {
            tree.node_mut(node)
                .unwrap()
                .set_text(key.as_str().unwrap())
                .unwrap();
        }
    })
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
}

fn grid_item(consumer: &Consumer, grid: &Grid, key: &str) -> AccessId {
    consumer.id(grid
        .node(&GridSlot::Item(key.into()))
        .unwrap_or_else(|| panic!("{key} is not mounted at {:?}", grid.scroll_offset())))
}

#[test]
fn responsive_grid_skins_keep_listbox_options_after_selection() {
    for (source, key) in GRID_SKINS {
        let (mut ui, viewport, mut grids) = mount_grid(source, key);
        let grid = grids.get_mut(viewport).unwrap();
        grid.set_sections(vec![GridSection {
            category: None,
            items: vec![item("atlas"), item("river")],
        }])
        .unwrap();
        sync_grid(&mut ui, grid, viewport);
        let mut consumer = Consumer::new(&ui);
        let root_id = consumer.id(viewport);
        let [atlas, river] = ["atlas", "river"].map(|key| grid_item(&consumer, grid, key));
        assert_eq!(consumer.node(root_id).role(), Role::ListBox);
        assert_eq!(consumer.node(atlas).data().is_selected(), Some(false));
        assert!(grid.select_item(&"atlas".into(), Default::default()));
        sync_grid(&mut ui, grid, viewport);
        #[cfg(feature = "registry-goldens")]
        capture_skin(&ui, key);
        consumer.replay(&ui);
        let options: Vec<_> = consumer
            .node(root_id)
            .filtered_children(&common_filter)
            .map(|node| (node.locate().0, node.role(), node.data().is_selected()))
            .collect();
        assert_eq!(
            options,
            [
                (atlas, Role::ListBoxOption, Some(true)),
                (river, Role::ListBoxOption, Some(false))
            ]
        );
    }
}

#[test]
fn studio_asset_grid_branches_forward_the_same_typed_selection_request() {
    let mut store = DataStore::new();
    let picked = store.path("picked");
    assert!(store.set(picked, UiValue::I64(7)));
    let mut ui = mount_with_store(
        r#"@fret(1)
import "@fret-ui/studio/themes/light.fret"
import "@fret-ui/studio/components/asset_grid.fret"
extern picked: RowKey?
action choice(Value?) = "choice"
template Main {
    col {
        width: 300px
        AssetGrid(selection: picked, tile_width: 48, tile_height: 32, view_height: 48) {
            on select(key) => emit choice(key)
        }
        AssetGrid(virtualized: true, selection: picked, view_height: 48, content_height: 48) {
            on select(key) => emit choice(key)
            slot default {
                row {
                    AssetTile(asset_key: 7, label: "Signed") {
                        root { width: 60px; height: 48px }
                    }
                    AssetTile(asset_key: 7u64, label: "Unsigned") {
                        root { width: 60px; height: 48px }
                    }
                }
            }
        }
    }
}
"#,
        store,
    );
    let mut grids = GridMounts::default();
    let pump = |ui: &mut FretTester, grids: &mut GridMounts| {
        ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
            let errors = grids.apply_delta(tree, store, Some(mount), delta, |_, _| {});
            assert!(errors.is_empty(), "{errors:?}");
        })
        .unwrap();
    };
    pump(&mut ui, &mut grids);
    let normal = keyed(&ui, "grid");
    let virtual_grid = keyed(&ui, "assets-listbox");
    let bounds = ui.tree.bounds(normal).unwrap();
    let grid = grids.get_mut(normal).unwrap();
    grid.set_viewport([f64::from(bounds.width), f64::from(bounds.height)])
        .unwrap();
    grid.set_sections(vec![GridSection {
        category: None,
        items: [RowKey::Int(7), RowKey::Uint(7)]
            .map(|key| GridItem {
                value: key.to_value(),
                key,
            })
            .into(),
    }])
    .unwrap();
    grid.sync_nodes(&mut ui.tree, normal, &[], |_, _| {})
        .unwrap();
    let [normal_signed, normal_unsigned] =
        [RowKey::Int(7), RowKey::Uint(7)].map(|key| grid.node(&GridSlot::Item(key)).unwrap());
    pump(&mut ui, &mut grids);

    let mount = ui.mounted().unwrap();
    let virtual_option = |label| {
        mount
            .live_nodes()
            .find(|&node| {
                mount.part(node) == Some("option")
                    && ui
                        .tree
                        .semantic_node(node)
                        .is_some_and(|sem| sem.label.as_deref() == Some(label))
            })
            .unwrap()
    };
    let virtual_signed = virtual_option("Signed");
    let virtual_unsigned = virtual_option("Unsigned");
    let selected = |ui: &FretTester, node| {
        ui.tree
            .semantic_flags(node)
            .contains(SemanticsFlags::SELECTED)
    };
    for node in [normal, virtual_grid] {
        assert!(!ui.tree.semantic_node(node).unwrap().multiselectable);
    }
    for (branch, signed, unsigned) in [
        ("default", normal_signed, normal_unsigned),
        ("virtual", virtual_signed, virtual_unsigned),
    ] {
        assert!(selected(&ui, signed));
        assert!(!selected(&ui, unsigned));
        let rect = ui.tree.visual_bounds(unsigned).unwrap();
        let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        let hit = ui.tree.hit_test(ui.root(), point);
        assert!(
            hit.is_some_and(|mut target| loop {
                if target == unsigned {
                    break true;
                }
                let Some(parent) = ui.tree.parent(target) else {
                    break false;
                };
                target = parent;
            }),
            "{branch} branch: {unsigned:?} is not hittable at {point:?}, hit {hit:?}"
        );
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let event = phase.at(PointerId::Mouse, point);
            let mut response = ui.dispatch_raw(event.clone());
            grids.handle_selection_input(
                &mut ui.tree,
                &mut ui.store,
                normal,
                &event,
                &mut response,
            );
        }
        let output = ui.take_output();
        assert!(
            matches!(
                output.actions.as_slice(),
                [UiAction::Trigger { action, payload: Some(UiValue::U64(7)), .. }]
                    if ui.store.action_interner().resolve(*action) == Some("choice")
            ),
            "{branch} branch: {:?}",
            output.actions
        );
        assert!(selected(&ui, signed));
        assert!(!selected(&ui, unsigned));
    }
    assert!(ui.store.set(picked, UiValue::U64(7)));
    pump(&mut ui, &mut grids);
    assert!(!selected(&ui, normal_signed));
    assert!(!selected(&ui, virtual_signed));
    assert!(selected(&ui, normal_unsigned));
    assert!(selected(&ui, virtual_unsigned));
    assert!(ui.take_output().actions.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    ResetCursor,
    Move(NavDirection),
}

fn mount_matrix_grid(source: &'static str, viewport_key: &str) -> (FretTester, NodeId, GridMounts) {
    let (mut ui, viewport, mut grids) = mount_grid(source, viewport_key);
    let grid = grids.get_mut(viewport).unwrap();
    grid.set_viewport([126.0, 72.0]).unwrap();
    grid.set_layout(GridLayout::Matrix {
        row_heights: vec![24.0; 6],
        column_widths: vec![42.0; 3],
    })
    .unwrap();
    for (row, column, name) in [
        (0, 2, "start"),
        (1, 0, "short"),
        (2, 0, "left"),
        (2, 2, "right"),
        (5, 2, "tail"),
    ] {
        grid.insert_cell(Cell::new(row, column), item(name))
            .unwrap();
    }
    let root = ui.root();
    let style = ui.tree.style(viewport).unwrap();
    ui.tree
        .node_mut(viewport)
        .unwrap()
        .set_style(style.with(|style| style.focus_mode = FocusMode::All))
        .unwrap();
    sync_grid(&mut ui, grid, viewport);
    assert!(ui.tree.set_focus_in(root, viewport));
    (ui, viewport, grids)
}

#[test]
fn matrix_grid_skins_replay_row_and_cell_coordinates_after_scrolling() {
    for (source, key) in GRID_SKINS {
        let (mut ui, viewport, mut grids) = mount_matrix_grid(source, key);
        let grid = grids.get_mut(viewport).unwrap();
        let mut consumer = Consumer::new(&ui);
        let root_id = consumer.id(viewport);
        let start = grid_item(&consumer, grid, "start");
        let root = consumer.node(root_id);
        assert_eq!(root.role(), Role::Grid);
        assert_eq!(root.data().row_count(), Some(6));
        let rows: Vec<_> = root
            .filtered_children(&common_filter)
            .map(|node| (node.role(), node.data().row_index()))
            .collect();
        assert_eq!(
            rows,
            [
                (Role::Row, Some(0)),
                (Role::Row, Some(1)),
                (Role::Row, Some(2))
            ]
        );
        let start_cell = consumer.node(start);
        let first_row = start_cell.filtered_parent(&common_filter).unwrap();
        assert_eq!(first_row.data().row_index(), Some(0));
        let columns: Vec<_> = first_row
            .filtered_children(&common_filter)
            .map(|node| (node.role(), node.data().column_index()))
            .collect();
        assert_eq!(
            columns,
            [
                (Role::GridCell, Some(0)),
                (Role::GridCell, Some(1)),
                (Role::GridCell, Some(2))
            ]
        );

        grid.scroll_to([0.0, f64::MAX]);
        assert!(grid.select_item(&"tail".into(), Default::default()));
        sync_grid(&mut ui, grid, viewport);
        consumer.replay(&ui);
        assert!(consumer.get(start).is_none());
        let tail = consumer.node(grid_item(&consumer, grid, "tail"));
        assert_eq!(tail.role(), Role::GridCell);
        assert_eq!(tail.data().column_index(), Some(2));
        assert_eq!(tail.data().is_selected(), Some(true));
        let last_row = tail.filtered_parent(&common_filter).unwrap();
        assert_eq!(last_row.role(), Role::Row);
        assert_eq!(last_row.data().row_index(), Some(5));
        assert_eq!(
            last_row.filtered_parent(&common_filter).unwrap().locate().0,
            root_id
        );
    }
}

fn replay_grid_keys(source: &'static str, viewport_key: &str, ops: &[UiOp]) -> bool {
    let (mut ui, viewport, mut grids) = mount_matrix_grid(source, viewport_key);
    let grid = grids.get_mut(viewport).unwrap();
    let path = ["start", "short", "right", "tail"];
    let mut cursor: Option<usize> = None;
    for &op in ops {
        match op {
            UiOp::ResetCursor => {
                cursor = Some(0);
                assert!(grid.select_item(&"start".into(), Default::default()));
            }
            UiOp::Move(direction) => {
                let next = cursor.map_or(0, |index| match direction {
                    NavDirection::Up => index.saturating_sub(1),
                    NavDirection::Down => (index + 1).min(path.len() - 1),
                    _ => unreachable!(),
                });
                let response =
                    ui.dispatch_with(key(KeyCode::Arrow(direction)), |tree, event, response| {
                        grid.handle_selection_input(tree, event, response);
                    });
                if cursor != Some(next) && !response.consumed {
                    return false;
                }
                cursor = Some(next);
            }
        }
        sync_grid(&mut ui, grid, viewport);
        if grid.selection_cursor().and_then(fret_grid::RowKey::as_str)
            != cursor.map(|index| path[index])
        {
            return false;
        }
    }
    true
}

#[test]
fn matrix_grid_skins_keep_the_desired_column_across_a_sparse_row() {
    let ops = [
        UiOp::ResetCursor,
        UiOp::Move(NavDirection::Down),
        UiOp::Move(NavDirection::Down),
        UiOp::Move(NavDirection::Down),
        UiOp::Move(NavDirection::Up),
        UiOp::Move(NavDirection::Up),
        UiOp::Move(NavDirection::Up),
    ];
    for (source, viewport) in GRID_SKINS {
        if let Some(minimal) = ddmin(&ops, |ops| !replay_grid_keys(source, viewport, ops)) {
            panic!("{viewport}: matrix navigation failed for {ops:?}; reduced to {minimal:?}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum WindowOp {
    Scroll(usize, f64),
    Refresh,
    Reveal(usize),
}

const WINDOW_OPS: [WindowOp; 9] = [
    WindowOp::Reveal(0),
    WindowOp::Scroll(1, 3.5),
    WindowOp::Refresh,
    WindowOp::Scroll(1, 8.0),
    WindowOp::Reveal(12),
    WindowOp::Refresh,
    WindowOp::Scroll(2, 6.0),
    WindowOp::Reveal(3),
    WindowOp::Refresh,
];
const BANDS: usize = 20;
const BAND_HEIGHT: f64 = 30.0;

fn band_key(index: usize) -> String {
    format!("band-{index}")
}

fn offset_for(op: WindowOp, previous: f64, extent: f64) -> f64 {
    let offset = match op {
        WindowOp::Scroll(index, within) => index as f64 * BAND_HEIGHT + within,
        WindowOp::Refresh => previous,
        WindowOp::Reveal(index) => {
            let start = index as f64 * BAND_HEIGHT;
            previous.clamp((start + BAND_HEIGHT - extent).min(start), start)
        }
    };
    offset.clamp(0.0, BANDS as f64 * BAND_HEIGHT - extent)
}

fn visible_bands(offset: f64, extent: f64) -> std::ops::Range<usize> {
    (offset / BAND_HEIGHT).floor() as usize..((offset + extent) / BAND_HEIGHT).ceil() as usize
}

fn check_window(
    ui: &FretTester,
    consumer: &mut Consumer,
    previous: &mut HashMap<usize, (NodeId, AccessId)>,
    visible: std::ops::Range<usize>,
    owner: NodeId,
    role: Role,
    node: impl Fn(usize) -> Option<NodeId>,
) -> bool {
    consumer.replay(ui);
    let Some(current) = visible
        .clone()
        .map(|index| {
            let node = node(index)?;
            Some((index, (node, consumer.bridge.published_id(node)?)))
        })
        .collect::<Option<HashMap<_, _>>>()
    else {
        return false;
    };
    let expected: Vec<_> = visible.clone().map(|index| current[&index].1).collect();
    let mut observed = Vec::new();
    collect_visible_ids(
        &consumer.node(consumer.id(owner)),
        role,
        &expected,
        &mut observed,
    );
    if observed != expected
        || previous.iter().any(|(index, identity)| {
            current
                .get(index)
                .is_some_and(|current| current != identity)
                || (node(*index).is_none() && consumer.get(identity.1).is_some())
        })
    {
        return false;
    }
    *previous = current;
    true
}

fn collect_visible_ids(
    node: &NodeRef<'_>,
    role: Role,
    expected: &[AccessId],
    observed: &mut Vec<AccessId>,
) {
    for child in node.filtered_children(&common_filter) {
        let id = child.locate().0;
        if child.role() == role && expected.contains(&id) {
            observed.push(id);
        } else {
            collect_visible_ids(&child, role, expected, observed);
        }
    }
}

fn replay_tree_window(source: &'static str, template: &str, ops: &[WindowOp]) -> bool {
    let mut ui = mount(source);
    let root = ui.root();
    let outline = keyed(&ui, "outline");
    let viewport = keyed(&ui, "rows");
    let control = ui.base.control(outline).unwrap();
    ui.layout();
    ui.with_mount(|tree, store, base, mount| {
        base.set_tree_view_skin(
            tree,
            store,
            mount,
            control,
            TreeViewSkin::new(Arc::clone(mount.module()), template, 20).with_overscan(0),
        )
        .unwrap();
        base.set_tree_view_rows(
            tree,
            store,
            control,
            (0..BANDS).map(|index| {
                let key = band_key(index);
                TreeRow::new(key.as_str(), key.as_str())
            }),
        )
        .unwrap();
        for index in 0..BANDS {
            base.set_tree_row_height(
                tree,
                store,
                control,
                &band_key(index),
                Some(BAND_HEIGHT as f32),
            )
            .unwrap();
        }
    })
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.set_focus_in(root, outline));
    let mut consumer = Consumer::new(&ui);
    let mut previous = HashMap::new();
    let extent = f64::from(ui.tree.scroll_viewport_rect(viewport).unwrap().height);
    let mut offset = 0.0;
    for &op in ops {
        offset = offset_for(op, offset, extent);
        match op {
            WindowOp::Scroll(..) => {
                let _ = ui.tree.set_scroll_offset(viewport, [0.0, offset as f32]);
            }
            WindowOp::Refresh => {}
            WindowOp::Reveal(index) => {
                if !ui.base.focus_tree_item(
                    &mut ui.tree,
                    root,
                    control,
                    &band_key(index),
                    SeatId::PRIMARY,
                ) {
                    return false;
                }
            }
        }
        ui.base
            .refresh_tree_view(&mut ui.tree, &mut ui.store, control)
            .unwrap();
        ui.layout();
        ui.base
            .refresh_tree_view(&mut ui.tree, &mut ui.store, control)
            .unwrap();
        let node = |index| {
            ui.base
                .tree_view(control)
                .unwrap()
                .row_node(&band_key(index))
        };
        if (f64::from(ui.tree.scroll_offset(viewport)[1]) - offset).abs() > 0.01
            || !check_window(
                &ui,
                &mut consumer,
                &mut previous,
                visible_bands(offset, extent),
                outline,
                Role::TreeItem,
                node,
            )
            || ui.tree.focused() != Some(outline)
            || matches!(op, WindowOp::Reveal(index) if ui.tree.semantic_node(outline).unwrap().active_descendant != node(index))
        {
            return false;
        }
    }
    true
}

fn replay_table_window(
    source: &'static str,
    table_key: &str,
    viewport_key: &str,
    ops: &[WindowOp],
) -> bool {
    let mut ui = mount_table(source);
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    let root = ui.root();
    let owner = keyed(&ui, table_key);
    let viewport = keyed(&ui, viewport_key);
    let table = tables.get_mut(viewport).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 100.0)])
        .unwrap();
    table
        .table
        .set_rows((0..BANDS).map(|index| Row::new(band_key(index))).collect())
        .unwrap();
    let mut request = WindowRequest {
        viewport: [300.0, 90.0],
        ..Default::default()
    };
    let mut window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let mut consumer = Consumer::new(&ui);
    let mut previous = HashMap::new();
    let mut offset = 0.0;
    for &op in ops {
        offset = offset_for(op, offset, request.viewport[1]);
        request.scroll[1] = if let WindowOp::Reveal(index) = op {
            if !table.focus_item(
                &mut ui.tree,
                root,
                SeatId::PRIMARY,
                TableRowKey::Data(band_key(index).into()),
                &window,
            ) {
                return false;
            }
            let Some(reveal) = table.take_scroll_request_in(&ui.tree) else {
                return false;
            };
            reveal
        } else {
            offset
        };
        window = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
            .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        table.settle_focus(&mut ui.tree);
        let node = |index| table.row_node(&TableRowKey::Data(band_key(index).into()));
        if window.scroll[1] != offset
            || !check_window(
                &ui,
                &mut consumer,
                &mut previous,
                visible_bands(offset, request.viewport[1]),
                owner,
                Role::Row,
                node,
            )
            || matches!(op, WindowOp::Reveal(index) if ui.tree.focused() != node(index))
        {
            return false;
        }
    }
    true
}

fn replay_grid_window(source: &'static str, viewport_key: &str, ops: &[WindowOp]) -> bool {
    let (mut ui, viewport, mut grids) = mount_grid(source, viewport_key);
    let root = ui.root();
    let grid = grids.get_mut(viewport).unwrap();
    let extent = 72.0;
    grid.set_viewport([42.0, extent]).unwrap();
    grid.set_options(fret_grid::GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid.set_layout(GridLayout::Responsive {
        tile_width: 42.0,
        tile_height: BAND_HEIGHT,
        header_height: 20.0,
    })
    .unwrap();
    grid.set_sections(vec![GridSection {
        items: (0..BANDS)
            .map(|index| {
                let key = band_key(index);
                GridItem {
                    key: key.as_str().into(),
                    value: key.as_str().into(),
                }
            })
            .collect(),
        ..Default::default()
    }])
    .unwrap();
    sync_grid(&mut ui, grid, viewport);
    let mut consumer = Consumer::new(&ui);
    let mut previous = HashMap::new();
    let mut offset = 0.0;
    for &op in ops {
        offset = offset_for(op, offset, extent);
        match op {
            WindowOp::Scroll(..) => grid.scroll_to([0.0, offset]),
            WindowOp::Refresh => grid.invalidate_content(),
            WindowOp::Reveal(index) => {
                if !grid.focus_item(&mut ui.tree, root, SeatId::PRIMARY, &band_key(index).into()) {
                    return false;
                }
            }
        }
        sync_grid(&mut ui, grid, viewport);
        grid.settle_focus(&mut ui.tree);
        let node = |index| grid.node(&GridSlot::Item(band_key(index).into()));
        if grid.scroll_offset()[1] != offset
            || !check_window(
                &ui,
                &mut consumer,
                &mut previous,
                visible_bands(offset, extent),
                viewport,
                Role::ListBoxOption,
                node,
            )
            || matches!(
                op,
                WindowOp::Reveal(index)
                    if ui.tree.focused() != Some(viewport)
                        || ui
                            .tree
                            .semantic_node(viewport)
                            .and_then(|node| node.active_descendant)
                            != node(index)
            )
        {
            return false;
        }
    }
    true
}

#[test]
fn family6_windows_replay_shrinkable_sequences_in_two_skins() {
    for (source, template, _) in TREE_SKINS {
        if let Some(minimal) = ddmin(&WINDOW_OPS, |ops| {
            !replay_tree_window(source, template, ops)
        }) {
            panic!("{template} failed with {minimal:?}");
        }
    }
    for (source, owner, _, viewport) in TABLE_SKINS {
        if let Some(minimal) = ddmin(&WINDOW_OPS, |ops| {
            !replay_table_window(source, owner, viewport, ops)
        }) {
            panic!("{owner} failed with {minimal:?}");
        }
    }
    for (source, viewport) in GRID_SKINS {
        if let Some(minimal) = ddmin(&WINDOW_OPS, |ops| {
            !replay_grid_window(source, viewport, ops)
        }) {
            panic!("{viewport} failed with {minimal:?}");
        }
    }
}

fn shift_page_down() -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::PageDown,
            fret_core::Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    }
}

#[test]
fn mounted_table_extends_selection_through_a_row_outside_the_window() {
    let (source, _, _, viewport_key) = TABLE_SKINS[0];
    let mut ui = mount_table(source);
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    let viewport = keyed(&ui, viewport_key);
    let table = tables.get_mut(viewport).unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 100.0)])
        .unwrap();
    table
        .table
        .set_rows((0..BANDS).map(|i| Row::new(band_key(i))).collect())
        .unwrap();
    let mut request = WindowRequest {
        viewport: [300.0, 90.0],
        ..Default::default()
    };
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let trailing = (0..BANDS)
        .take_while(|&i| {
            table
                .row_node(&TableRowKey::Data(band_key(i).into()))
                .is_some()
        })
        .last()
        .unwrap();
    let anchor = band_key(trailing);
    let anchor_node = table
        .row_node(&TableRowKey::Data(anchor.as_str().into()))
        .unwrap();
    let surface = ui.root();
    assert!(ui.tree.set_focus_in(surface, anchor_node));
    assert!(table.handle_row_key(&mut ui.tree, &window, &shift_page_down()));
    request.scroll[1] = table.take_scroll_request_in(&ui.tree).unwrap();
    assert!(request.scroll[1] > 0.0);
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, bind_table_cell)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    table.settle_focus(&mut ui.tree);
    let endpoint = table
        .table
        .row_selection()
        .cursor(SeatId::PRIMARY)
        .unwrap()
        .range_head
        .as_ref()
        .unwrap();
    let endpoint_node = table
        .row_node(&TableRowKey::Data(endpoint.clone()))
        .unwrap();
    assert_eq!(ui.tree.focused(), Some(endpoint_node));
    let selected = table.table.row_selection();
    assert!(selected.len() > 2);
    assert!(selected.contains(anchor.as_str()));
    assert!(selected.contains(band_key(trailing + 1).as_str()));
    let accessibility = Consumer::new(&ui);
    assert_eq!(
        accessibility
            .node(accessibility.id(endpoint_node))
            .data()
            .is_selected(),
        Some(true)
    );
}

#[test]
fn mounted_grid_pages_to_a_fresh_occupant_with_a_stable_accessibility_owner() {
    let (source, key) = GRID_SKINS[0];
    let (mut ui, viewport, mut grids) = mount_grid(source, key);
    let grid = grids.get_mut(viewport).unwrap();
    grid.set_viewport([42.0, 72.0]).unwrap();
    grid.set_sections(vec![GridSection {
        items: (0..BANDS)
            .map(|index| {
                let key = band_key(index);
                GridItem {
                    key: key.as_str().into(),
                    value: key.as_str().into(),
                }
            })
            .collect(),
        ..Default::default()
    }])
    .unwrap();
    sync_grid(&mut ui, grid, viewport);
    let surface = ui.root();
    let anchor = band_key(2);
    assert!(grid.select_item(&anchor.as_str().into(), Default::default()));
    assert!(grid.focus_item(
        &mut ui.tree,
        surface,
        SeatId::PRIMARY,
        &anchor.as_str().into()
    ));
    grid.settle_focus(&mut ui.tree);
    let mut accessibility = Consumer::new(&ui);
    let owner = accessibility.id(viewport);
    let old_item = grid_item(&accessibility, grid, &anchor);
    let event = shift_page_down();
    let response = ui.dispatch_with(event, |tree, event, response| {
        assert!(grid.handle_selection_input(tree, event, response));
    });
    assert!(response.consumed);
    sync_grid(&mut ui, grid, viewport);
    grid.settle_focus(&mut ui.tree);
    let endpoint = grid.selection_cursor().unwrap().as_str().unwrap();
    assert_ne!(endpoint, anchor);
    assert!(grid.scroll_offset()[1] > 0.0);
    accessibility.replay(&ui);
    let next_item = grid_item(&accessibility, grid, endpoint);
    assert_ne!(old_item, next_item);
    assert_eq!(accessibility.id(viewport), owner);
    assert_eq!(
        accessibility.node(owner).data().active_descendant(),
        Some(next_item)
    );
}

#[test]
fn mounted_table_keeps_inline_edit_across_scroll_and_cancels_header_gestures() {
    let (source, _, _, viewport_key) = TABLE_SKINS[0];
    let mut ui = mount_table(source);
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    let viewport = keyed(&ui, viewport_key);
    let table = tables.get_mut(viewport).unwrap();
    table
        .table
        .set_columns([ColumnDef::new("name", 100.0), ColumnDef::new("rank", 100.0)].into())
        .unwrap();
    table
        .table
        .set_rows((0..BANDS).map(|i| Row::new(band_key(i))).collect())
        .unwrap();
    let request = WindowRequest {
        viewport: [300.0, 90.0],
        ..Default::default()
    };
    let first = table.table.window(request);
    let bind = |tree: &mut fret_core::UiTree, change: TableNodeChange<'_>| {
        if let TableNodeChange::Cell(fret_table::PoolChange::Bind { node, .. }) = change {
            bind_table_cell(tree, change);
            tree.set_text_input(node, Some(Default::default()));
            let style = tree
                .style(node)
                .unwrap()
                .with(|style| style.focus_mode = FocusMode::All);
            tree.node_mut(node).unwrap().set_style(style).unwrap();
        }
    };
    table.reconcile_nodes(&mut ui.tree, &first, bind).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let cell = CellKey {
        row: band_key(0).into(),
        column: "name".into(),
    };
    let editor = table.cell_node(&cell).unwrap();
    let stamp = ui.tree.occupant_id(editor).unwrap();
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    assert!(
        ui.dispatch(InputEvent::TextCommit(" draft".into()))
            .consumed
    );
    let draft = ui.tree.text_edit(editor).unwrap().draft().to_owned();
    assert!(draft.ends_with(" draft"));
    let scrolled = table.table.window(WindowRequest {
        scroll: [0.0, 150.0],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &scrolled, bind)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(table.cell_node(&cell), Some(editor));
    assert!(stamp.is_live_in(&ui.tree));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), draft);
    ui.dispatch(key(KeyCode::Escape));

    let name = keyed(&ui, "name");
    let rank = keyed(&ui, "rank");
    let divider = ui
        .tree
        .find_by_key(ui.tree.parent(name).unwrap(), "data_table_resize")
        .unwrap();
    let point = |ui: &FretTester, node| {
        let bounds = ui.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    };
    let send = |ui: &mut FretTester, table: &mut fret_table::MountedTable, event| {
        ui.dispatch_with(event, |tree, event, response| {
            table.handle_input(tree, event, response);
        });
    };
    let mouse = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let start = point(&ui, divider);
    let end = [start[0] + 24.0, start[1]];
    let original = table.table.column("name").unwrap().size;
    send(&mut ui, table, down.at(mouse, start));
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, divider);
    send(
        &mut ui,
        table,
        PointerPhase::Move([24.0, 0.0]).at(mouse, end),
    );
    assert!(table.table.column("name").unwrap().size > original);
    send(&mut ui, table, key(KeyCode::Escape));
    assert_eq!(table.table.column("name").unwrap().size, original);
    assert!(ui.tree.pointer_capture(mouse).is_none());
    send(&mut ui, table, up.at(mouse, end));

    let start = point(&ui, name);
    let mut end = point(&ui, rank);
    end[0] += 12.0;
    send(&mut ui, table, down.at(mouse, start));
    send(
        &mut ui,
        table,
        PointerPhase::Move([end[0] - start[0], 0.0]).at(mouse, end),
    );
    assert!(table.column_drop_slot().is_some());
    send(&mut ui, table, InputEvent::WindowFocus(false));
    assert!(table.column_drop_slot().is_none());
    assert!(ui.tree.pointer_capture(mouse).is_none());
    send(&mut ui, table, InputEvent::WindowFocus(true));
    send(&mut ui, table, up.at(mouse, end));
    assert!(table.take_column_order_change().is_none());
    let order = table.table.window(request).columns;
    assert_eq!(
        order
            .iter()
            .map(|column| column.key.as_str())
            .collect::<Vec<_>>(),
        ["name", "rank"]
    );
}
