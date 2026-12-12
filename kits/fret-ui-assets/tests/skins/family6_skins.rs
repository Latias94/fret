use std::{collections::HashMap, time::Duration};

use accesskit_consumer::{NodeRef, Tree, common_filter};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, NodeId as AccessId, Role, TreeId, TreeUpdate},
};
use fret_base::{CONTROL_TAGS, RowKey, TreeRow};
use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId,
    SeatId, UiAction, UiValue,
    input::PointerPhase,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags},
    text::TextLayoutCache,
};
use fret_data::{DataStore, patch::MountOptions};
use fret_grid::{
    Cell, DATA_GRID_TAG, Grid, GridItem, GridLayout, GridMounts, GridSection, GridSlot,
};
use fret_table::{
    CellKey, ColumnDef, ColumnKey, DATA_TABLE_TAG, Row, SelectionMode, SortColumn, SortDirection,
    TableNodeChange, TableRowKey, Tables, WindowRequest,
};
use fret_test::{FretTester, ddmin};

use super::common::{IgnoreChanges, record};

fn mount(source: &'static str) -> FretTester {
    mount_with_store(source, DataStore::new())
}

fn mount_with_store(source: &'static str, store: DataStore) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(source);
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
        r#"@fret(1)

import "@fret_ui/studio/themes/light.fret"

import { TreeOutliner } from "@fret_ui/studio/components/tree_outliner.fret"

state selection: List<RowKey> = [1u64]

export component Main() {
    TreeOutliner(view_height: 120px, row_capacity: 20, selection <=> selection, w: 300px)
}
"#,
        "TreeOutlinerPoolRow",
        "row",
    ),
    (
        r#"@fret(1)

import "@fret_ui/studio/themes/light.fret"

import { WorkbenchOutliner } from "@fret_ui/studio/components/workbench_outliner.fret"

state search: String = ""

export component Main() {
    WorkbenchOutliner(query <=> search, w: 300px, h: 208px)
}
"#,
        "WorkbenchOutlinerPoolRow",
        "row",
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
        ui.with_mount(|tree, store, base, _| {
            let mut child = TreeRow::new_typed(2u64, "Camera");
            child.parent = Some(1u64.into());
            base.set_tree_view_rows_by_key(
                tree,
                store,
                control,
                [
                    TreeRow::new_typed(1u64, "Scene"),
                    child,
                    TreeRow::new_typed(3u64, "Light"),
                ],
            )
            .unwrap();
        })
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let row = |ui: &FretTester, key: u64| {
            ui.base
                .tree_view(control)
                .unwrap()
                .row_node_by_key(&key.into())
        };
        let folder = row(&ui, 1).unwrap();
        assert_eq!(ui.tree.find_by_key(folder, item_id), Some(folder));
        assert!(ui.tree.set_focus_in(root, outline));

        let mut consumer = Consumer::new(&ui);
        let outline_id = consumer.id(outline);
        let folder_id = consumer.id(folder);
        let light_id = consumer.id(row(&ui, 3).unwrap_or_else(|| {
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
        let camera = row(&ui, 2).unwrap();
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
        let fresh_camera = consumer.id(row(&ui, 2).unwrap());
        assert_ne!(fresh_camera, camera_id);
        assert_eq!(consumer.node(fresh_camera).data().is_expanded(), None);
    }
}

const TABLE_SKINS: [(&str, &str, &str, &str); 2] = [
    (
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { DataTable, DataTableColumn } from "@fret_ui/app/components/data_table.fret"

extern headings: List<DataTableColumn>

export component Main() {
    DataTable(label: "Files", viewport_height: 90, columns: headings, w: 300px)
}
"#,
        "data_table",
        "data_table_columns",
        "data_table_viewport",
    ),
    (
        r#"@fret(1)

export component Main() {
    col &sheet(key: "sheet", role: .table, a11y_label: "Files", w: 300px, bg: #f4f4f6) {
        text("File inventory", h: 24px)
        row &fixed_header(key: "fixed_header", role: .row, h: 26px) as part columns {
            frame(role: .box) {
                frame &name(key: 1u64, role: .columnheader, a11y_label: "Name", w: 100px) {
                    text("N")
                }
            }
            frame(role: .box) {
                frame &rank(key: 2u64, role: .columnheader, a11y_label: "Rank", w: 100px) {
                    text("R")
                }
            }
        }
        data_table &body(key: "body", role: .box, w: 100%, h: 90px, row_height: 30px, overflow: .clip)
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
                [(1_u64, "Name"), (2_u64, "Rank")]
                    .into_iter()
                    .map(|(key, label)| { record([("id", key.into()), ("label", label.into())]) })
                    .collect()
            )
        )
    );
    mount_with_store(source, store)
}

fn bind_table_cell(tree: &mut fret_core::UiTree, change: TableNodeChange<'_>) {
    if let TableNodeChange::Cell(fret_table::PoolChange::Bind { key, node, .. }) = change {
        let row = key.row.as_str();
        let label = if key.column == RowKey::from(1_u64).focus_key() {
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

fn column_keys() -> [ColumnKey; 2] {
    [1_u64, 2].map(|id| RowKey::from(id).focus_key())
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
    let [name_key, rank_key] = column_keys();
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
                [&name_key, &rank_key]
                    .map(|key| ColumnDef::new(key.clone(), 100.0))
                    .into(),
            )
            .unwrap();
        table
            .table
            .set_rows(
                [("alpha", 1), ("beta", 3), ("gamma", 2), ("delta", 4)]
                    .map(|(key, rank)| {
                        let mut row = Row::new(key);
                        row.cells.insert(rank_key.clone(), UiValue::I64(rank));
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
            column: rank_key.clone(),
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
        assert!(table.table.select_cell("beta", &rank_key, false, false));
        table.table.set_sort(vec![SortColumn {
            column: rank_key.clone(),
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
        let name_header = consumer.id(keyed(&ui, &name_key));
        let rank_header = consumer.id(keyed(&ui, &rank_key));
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
        assert!(table.table.move_column(&rank_key, 0));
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
        assert!(table.table.set_column_visible(&rank_key, false));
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
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { DataGrid } from "@fret_ui/app/components/data_grid.fret"

export component Main() {
    DataGrid(viewport_height: 72, tile_width: 42, tile_height: 24, w: 300px) {
        fill header {
            text("Assets")
        }
    }
}
"#,
        "data_grid_viewport",
    ),
    (
        r#"@fret(1)

import "@fret_ui/studio/themes/light.fret"

import { AssetGrid } from "@fret_ui/studio/components/asset_grid.fret"

export component Main() {
    AssetGrid(view_height: 72px, tile_width: 42px, tile_height: 24px, w: 300px)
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

fn item(key: u64, label: &str) -> GridItem {
    GridItem {
        key: key.into(),
        value: label.into(),
    }
}

fn sync_grid(ui: &mut FretTester, grid: &mut Grid, viewport: NodeId) {
    let mut bindings = Vec::new();
    grid.sync_nodes(&mut ui.tree, viewport, &[], |_, change| {
        if let fret_grid::PoolChange::Bind {
            key: GridSlot::Item(key),
            node,
            ..
        } = change
        {
            bindings.push((key.clone(), node));
        }
    })
    .unwrap();
    for (key, node) in bindings {
        let label = grid.item(&key).unwrap().value.as_str().unwrap();
        ui.tree.node_mut(node).unwrap().set_text(label).unwrap();
    }
    ui.pump(Duration::ZERO).unwrap();
}

fn sync_grid_selection(ui: &mut FretTester, grids: &mut GridMounts, viewport: NodeId) {
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        let errors = grids.apply_delta(tree, store, Some(mount), delta, |_, _| {});
        assert!(errors.is_empty(), "{errors:?}");
    })
    .unwrap();
    sync_grid(ui, grids.get_mut(viewport).unwrap(), viewport);
}

fn activate_grid_item(ui: &mut FretTester, grids: &mut GridMounts, viewport: NodeId, key: u64) {
    let surface = ui.root();
    let node = grids
        .get(viewport)
        .unwrap()
        .node(&GridSlot::Item(key.into()))
        .unwrap();
    let request = SemanticActionRequest::new(&ui.tree, node, SemanticsActions::ACTIVATE, None);
    assert!(grids.handle_selection_action(&mut ui.tree, &mut ui.store, surface, viewport, request));
    sync_grid_selection(ui, grids, viewport);
}

fn grid_item(consumer: &Consumer, grid: &Grid, key: &RowKey) -> AccessId {
    consumer.id(grid
        .node(&GridSlot::Item(key.clone()))
        .unwrap_or_else(|| panic!("{key:?} is not mounted at {:?}", grid.scroll_offset())))
}

#[test]
fn responsive_grid_skins_keep_listbox_options_after_selection() {
    for (source, key) in GRID_SKINS {
        let (mut ui, viewport, mut grids) = mount_grid(source, key);
        let grid = grids.get_mut(viewport).unwrap();
        grid.set_sections(vec![GridSection {
            category: None,
            items: vec![item(1, "atlas"), item(2, "river")],
        }])
        .unwrap();
        sync_grid(&mut ui, grid, viewport);
        let mut consumer = Consumer::new(&ui);
        let root_id = consumer.id(viewport);
        let [atlas, river] = [1_u64, 2].map(|key| grid_item(&consumer, grid, &key.into()));
        assert_eq!(consumer.node(root_id).role(), Role::ListBox);
        assert_eq!(consumer.node(atlas).data().is_selected(), Some(false));
        activate_grid_item(&mut ui, &mut grids, viewport, 1);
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
    const SECOND_KEY: u64 = (1 << 63) | 7;
    let mut store = DataStore::new();
    let picked = store.path("picked");
    assert!(store.set(picked, UiValue::U64(7)));
    let mut ui = mount_with_store(
        r#"@fret(1)

import "@fret_ui/studio/themes/light.fret"

import { AssetGrid, AssetTile } from "@fret_ui/studio/components/asset_grid.fret"

extern picked: RowKey?

action choice(RowKey?) = "choice"

export component Main() {
    col(w: 300px) {
        AssetGrid(selection: picked, tile_width: 48px, tile_height: 32px, view_height: 48px) {
            on select(key) => emit choice(key)
        }
        AssetGrid(virtualized: true, selection: picked, view_height: 48px, content_height: 48px) {
            on select(key) => emit choice(key)
            fill virtual_rows {
                row() {
                    AssetTile(asset_key: 7u64, label: "First asset", w: 60px, h: 48px)
                        as part option = option
                    AssetTile(asset_key: 9223372036854775815u64, label: "Second asset", w: 60px, h: 48px)
                        as part option = option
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
        items: [RowKey::Uint(7), RowKey::Uint(SECOND_KEY)]
            .map(|key| GridItem {
                value: key.to_value(),
                key,
            })
            .into(),
    }])
    .unwrap();
    grid.sync_nodes(&mut ui.tree, normal, &[], |_, _| {})
        .unwrap();
    let [normal_first, normal_second] = [RowKey::Uint(7), RowKey::Uint(SECOND_KEY)]
        .map(|key| grid.node(&GridSlot::Item(key)).unwrap());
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
    let virtual_first = virtual_option("First asset");
    let virtual_second = virtual_option("Second asset");
    let selected = |ui: &FretTester, node| {
        ui.tree
            .semantic_flags(node)
            .contains(SemanticsFlags::SELECTED)
    };
    for node in [normal, virtual_grid] {
        assert!(!ui.tree.semantic_node(node).unwrap().multiselectable);
    }
    for (branch, first, second) in [
        ("default", normal_first, normal_second),
        ("virtual", virtual_first, virtual_second),
    ] {
        assert!(selected(&ui, first));
        assert!(!selected(&ui, second));
        let rect = ui.tree.visual_bounds(second).unwrap();
        let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        let hit = ui.tree.hit_test(ui.root(), point);
        assert!(
            hit.is_some_and(|mut target| loop {
                if target == second {
                    break true;
                }
                let Some(parent) = ui.tree.parent(target) else {
                    break false;
                };
                target = parent;
            }),
            "{branch} branch: {second:?} is not hittable at {point:?}, hit {hit:?}"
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
                [UiAction::Trigger { action, payload: Some(UiValue::U64(SECOND_KEY)), .. }]
                    if ui.store.action_interner().resolve(*action) == Some("choice")
            ),
            "{branch} branch: {:?}",
            output.actions
        );
        assert!(selected(&ui, first));
        assert!(!selected(&ui, second));
    }
    assert!(ui.store.set(picked, UiValue::U64(SECOND_KEY)));
    pump(&mut ui, &mut grids);
    assert!(!selected(&ui, normal_first));
    assert!(!selected(&ui, virtual_first));
    assert!(selected(&ui, normal_second));
    assert!(selected(&ui, virtual_second));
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
    for (row, column, id, name) in [
        (0, 2, 1, "start"),
        (1, 0, 2, "short"),
        (2, 0, 3, "left"),
        (2, 2, 4, "right"),
        (5, 2, 5, "tail"),
    ] {
        grid.insert_cell(Cell::new(row, column), item(id, name))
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
        let start = grid_item(&consumer, grid, &1_u64.into());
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
        sync_grid(&mut ui, grid, viewport);
        activate_grid_item(&mut ui, &mut grids, viewport, 5);
        consumer.replay(&ui);
        assert!(consumer.get(start).is_none());
        let tail = consumer.node(grid_item(
            &consumer,
            grids.get(viewport).unwrap(),
            &5_u64.into(),
        ));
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
    let path = [1_u64, 2, 4, 5].map(RowKey::from);
    let mut cursor: Option<usize> = None;
    for &op in ops {
        match op {
            UiOp::ResetCursor => {
                cursor = Some(0);
                activate_grid_item(&mut ui, &mut grids, viewport, 1);
            }
            UiOp::Move(direction) => {
                let next = cursor.map_or(0, |index| match direction {
                    NavDirection::Up => index.saturating_sub(1),
                    NavDirection::Down => (index + 1).min(path.len() - 1),
                    _ => unreachable!(),
                });
                let event = key(KeyCode::Arrow(direction));
                let mut response = ui.dispatch_raw(event.clone());
                grids.handle_selection_input(
                    &mut ui.tree,
                    &mut ui.store,
                    viewport,
                    &event,
                    &mut response,
                );
                if cursor != Some(next) && !response.consumed {
                    return false;
                }
                cursor = Some(next);
                sync_grid_selection(&mut ui, &mut grids, viewport);
            }
        }
        if grids.get(viewport).unwrap().selection_cursor() != cursor.map(|index| &path[index]) {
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

fn replay_tree_window(source: &'static str, ops: &[WindowOp]) -> bool {
    let mut ui = mount(source);
    let root = ui.root();
    let outline = keyed(&ui, "outline");
    let viewport = keyed(&ui, "rows");
    let control = ui.base.control(outline).unwrap();
    ui.layout();
    ui.with_mount(|tree, store, base, _| {
        base.set_tree_view_rows_by_key(
            tree,
            store,
            control,
            (0..BANDS).map(|index| {
                let key = band_key(index);
                TreeRow::new_typed(index as u64, key)
            }),
        )
        .unwrap();
        for index in 0..BANDS {
            base.set_tree_row_height(
                tree,
                store,
                control,
                RowKey::from(index as u64).focus_key().as_str(),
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
                if !ui.base.focus_tree_item_by_key(
                    &mut ui.tree,
                    root,
                    control,
                    &RowKey::from(index as u64),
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
                .row_node_by_key(&RowKey::from(index as u64))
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
        .set_columns(vec![ColumnDef::new(column_keys()[0].clone(), 100.0)])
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
        if let Some(minimal) = ddmin(&WINDOW_OPS, |ops| !replay_tree_window(source, ops)) {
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
        .set_columns(vec![ColumnDef::new(column_keys()[0].clone(), 100.0)])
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
            .map(|index| item(index as u64 + 1, &band_key(index)))
            .collect(),
        ..Default::default()
    }])
    .unwrap();
    sync_grid(&mut ui, grid, viewport);
    let surface = ui.root();
    let anchor = RowKey::from(3_u64);
    activate_grid_item(&mut ui, &mut grids, viewport, 3);
    let grid = grids.get_mut(viewport).unwrap();
    assert!(grid.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, &anchor));
    grid.settle_focus(&mut ui.tree);
    let mut accessibility = Consumer::new(&ui);
    let owner = accessibility.id(viewport);
    let old_item = grid_item(&accessibility, grid, &anchor);
    let event = shift_page_down();
    let mut response = ui.dispatch_raw(event.clone());
    assert!(grids.handle_selection_input(
        &mut ui.tree,
        &mut ui.store,
        viewport,
        &event,
        &mut response
    ));
    assert!(response.consumed);
    sync_grid_selection(&mut ui, &mut grids, viewport);
    let grid = grids.get_mut(viewport).unwrap();
    grid.settle_focus(&mut ui.tree);
    let endpoint = grid.selection_cursor().unwrap();
    assert_ne!(endpoint, &anchor);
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
    let [name_key, rank_key] = column_keys();
    table
        .table
        .set_columns(
            [&name_key, &rank_key]
                .map(|key| ColumnDef::new(key.clone(), 100.0))
                .into(),
        )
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
        column: name_key.clone(),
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

    let name = keyed(&ui, &name_key);
    let rank = keyed(&ui, &rank_key);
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
    let original = table.table.column(&name_key).unwrap().size;
    send(&mut ui, table, down.at(mouse, start));
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, divider);
    send(
        &mut ui,
        table,
        PointerPhase::Move([24.0, 0.0]).at(mouse, end),
    );
    assert!(table.table.column(&name_key).unwrap().size > original);
    send(&mut ui, table, key(KeyCode::Escape));
    assert_eq!(table.table.column(&name_key).unwrap().size, original);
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
        [name_key.as_str(), rank_key.as_str()]
    );
}
