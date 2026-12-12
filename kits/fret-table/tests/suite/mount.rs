use std::{sync::Arc, time::Duration};

use fret_core::{
    ActiveInputDevice, CommitPolicy, InputDeviceId, InputEvent, InputResponse, NodeId, NodeKind,
    PointerButton, PointerDispatchOptions, PointerId, PseudoState, SeatId, UiTree, UiValue,
    WriteBinding,
    input::{DragKindId, DragPayload, KeyCode, KeyStroke, Modifiers, NavDirection, PointerPhase},
    layout::{LayoutPass, OverflowAnchor, Size, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_table::{
    CellKey, ColumnDef, ColumnPin, DATA_TABLE_TAG, DEFAULT_ROW_HEIGHT, Filter, MountedTable,
    PoolChange, Row, SelectionMode, SortColumn, SortDirection, TableNodeChange, TableRowKey,
    TableWindow, Tables, WindowRequest,
};
use fret_test::FretTester;

const SOURCE: &str = r#"@fret(1)

extern readonly row_height: Length

component Orders() wraps headless::DataTable {
    scroll_view &orders(w: 120px, h: 120px, row_height: row_height, axis: .y) {
        frame &divider(w: 8px, h: 20px)
    }
}
export component Main() {
    Orders()
}
"#;

#[test]
fn cancelled_seat_scroll_request_falls_back_to_the_remaining_reveal() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let outside = ui
        .tree
        .spawn_child(surface, NodeKind::Box, Default::default())
        .unwrap();
    ui.tree
        .set_control_focus_mode(outside, Some(fret_core::FocusMode::All));
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["first", "second", "third", "last"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 20.0],
        ..Default::default()
    };
    let window = table.table.window(request);
    let primary = SeatId::PRIMARY;
    let other = SeatId(7);
    let row = |key: &str| TableRowKey::Data(key.into());
    assert!(table.focus_item(&mut ui.tree, surface, primary, row("third"), &window));
    let primary_offset = table.take_scroll_request_in(&ui.tree).unwrap();
    assert!(table.focus_item(&mut ui.tree, surface, other, row("last"), &window));
    assert!(table.table.resize_row("first", Some(20.5)));
    let _ = table.table.window(request);
    assert!(ui.tree.set_focus_for_seat(surface, other, outside));
    assert_eq!(
        table.take_scroll_request_in(&ui.tree),
        Some(primary_offset + 10.0)
    );
    assert!(ui.tree.set_focus_for_seat(surface, primary, outside));
    assert_eq!(table.take_scroll_request_in(&ui.tree), None);
}

struct Fixture {
    tree: UiTree,
    store: DataStore,
    mounted: MountedBlueprint,
    tables: Tables,
    id: NodeId,
    divider: NodeId,
}

impl Fixture {
    fn new() -> Self {
        Self::from_source(SOURCE)
    }

    fn from_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let height = store.path("row_height");
        let _ = store.set(height, fret_core::layout::Length::Px(10.5).into());
        let mounted = parse_blueprint(source)
            .unwrap()
            .compile(&[DATA_TABLE_TAG])
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let id = tree.children(mounted.root())[0];
        let divider = tree.children(id)[0];
        let mut tables = Tables::default();
        let delta = mounted.take_delta(&mut store);
        tables.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
        Self {
            tree,
            store,
            mounted,
            tables,
            id,
            divider,
        }
    }

    fn deliver_delta(&mut self) {
        let delta = self.mounted.take_delta(&mut self.store);
        self.tables.apply_delta(
            &mut self.tree,
            &self.store,
            Some(&self.mounted),
            &delta,
            |_, _| {},
        );
    }

    fn reload(&mut self, source: &str) {
        self.store
            .reload_mount_with(
                &mut self.tree,
                &mut self.mounted,
                parse_blueprint(source).unwrap(),
                &mut (),
            )
            .unwrap();
        self.deliver_delta();
    }

    fn reset_state(&mut self) {
        self.mounted
            .hard_reset_state(&mut self.tree, &mut self.store)
            .unwrap();
        self.deliver_delta();
    }

    fn resize_input(&mut self, event: InputEvent, start: bool) -> InputResponse {
        self.resize_input_on(InputDeviceId::DEFAULT, event, start)
    }

    fn resize_input_on(
        &mut self,
        device: InputDeviceId,
        event: InputEvent,
        start: bool,
    ) -> InputResponse {
        let mut response = self.tree.dispatch_with_pointer_options(
            self.mounted.root(),
            event.clone(),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
        let table = self.tables.get_mut(self.id).unwrap();
        let divider = start.then_some((self.divider, "name"));
        table.handle_resize_input(&mut self.tree, divider, &event, &mut response);
        response
    }

    fn into_tester(self, size: (f32, f32)) -> (FretTester, Tables, NodeId) {
        (
            FretTester::new(self.tree, self.store, self.mounted.root(), size),
            self.tables,
            self.id,
        )
    }
}

#[test]
fn table_resize_tracks_the_device_even_with_another_mouse_press() {
    let mut ui = Fixture::new();
    ui.tables
        .get_mut(ui.id)
        .unwrap()
        .table
        .set_columns(vec![ColumnDef::new("name", 40.0)])
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])));
    let bounds = ui.tree.bounds(ui.divider).unwrap();
    let [x, y] = [bounds.x + 2.0, bounds.y + 2.0];
    let owner = InputDeviceId(11);
    let other = InputDeviceId::DEFAULT;
    let id = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary).at(id, [x, y]);
    let width = |ui: &Fixture| {
        ui.tables
            .get(ui.id)
            .unwrap()
            .table
            .column("name")
            .unwrap()
            .size
    };

    assert!(ui.resize_input_on(owner, down.clone(), true).consumed);
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(owner, id)
            .map(|capture| capture.target),
        Some(ui.divider)
    );
    ui.resize_input_on(other, down.clone(), true);
    ui.resize_input_on(
        owner,
        PointerPhase::Move([20.0, 0.0]).at(id, [x + 20.0, y]),
        false,
    );
    assert_eq!(width(&ui), 60.0);
    for event in [
        PointerPhase::Move([60.0, 0.0]).at(id, [x + 60.0, y]),
        PointerPhase::Up(PointerButton::Primary).at(id, [x + 60.0, y]),
        InputEvent::PointerCancel { id },
    ] {
        ui.resize_input_on(other, event, false);
        assert_eq!(width(&ui), 60.0);
        assert!(ui.tree.pointer_capture_for_device(owner, id).is_some());
    }
    assert!(
        ui.resize_input_on(
            owner,
            PointerPhase::Up(PointerButton::Primary).at(id, [x + 25.0, y]),
            false
        )
        .consumed
    );
    assert_eq!(width(&ui), 65.0);
    assert!(ui.tree.pointer_capture_for_device(owner, id).is_none());

    assert!(ui.resize_input_on(owner, down, true).consumed);
    ui.resize_input_on(
        owner,
        PointerPhase::Move([30.0, 0.0]).at(id, [x + 30.0, y]),
        false,
    );
    assert_eq!(width(&ui), 95.0);
    assert!(
        ui.resize_input_on(owner, InputEvent::PointerCancel { id }, false)
            .consumed
    );
    assert_eq!(width(&ui), 65.0);
}

#[test]
fn host_column_updates_retire_a_resize_without_restoring_the_old_width() {
    for update_specification in [true, false] {
        for terminal_release in [true, false] {
            let mut ui = Fixture::new();
            let table = &mut ui.tables.get_mut(ui.id).unwrap().table;
            table
                .set_columns(vec![ColumnDef::new("name", 40.0)])
                .unwrap();
            ui.tree
                .layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])));
            let bounds = ui.tree.bounds(ui.divider).unwrap();
            let point = [bounds.x + 2.0, bounds.y + 2.0];
            let [x, y] = point;
            let id = PointerId::Mouse;
            let primary = PointerButton::Primary;
            let width = |ui: &Fixture| {
                ui.tables
                    .get(ui.id)
                    .unwrap()
                    .table
                    .column("name")
                    .unwrap()
                    .size
            };
            assert!(
                ui.resize_input(PointerPhase::Down(primary).at(id, point), true)
                    .consumed
            );
            assert!(
                ui.resize_input(PointerPhase::Move([20.0, 0.0]).at(id, [x + 20.0, y]), false)
                    .consumed
            );
            assert_eq!(width(&ui), 60.0);

            let table = &mut ui.tables.get_mut(ui.id).unwrap().table;
            if update_specification {
                table
                    .set_columns(vec![ColumnDef::new("name", 80.0)])
                    .unwrap();
                // Cancellation can be the first continuation after a specification change.
                if terminal_release {
                    ui.resize_input(PointerPhase::Move([30.0, 0.0]).at(id, [x + 50.0, y]), false);
                    assert_eq!(width(&ui), 80.0);
                }
            } else {
                assert!(table.set_column_size("name", 80.0));
            }
            let terminal = if terminal_release {
                PointerPhase::Up(primary).at(id, [x + 55.0, y])
            } else {
                InputEvent::PointerCancel { id }
            };
            ui.resize_input(terminal, false);
            assert!(ui.tree.pointer_capture(id).is_none());
            assert_eq!(width(&ui), 80.0);

            assert!(
                ui.resize_input(PointerPhase::Down(primary).at(id, point), true)
                    .consumed
            );
            ui.resize_input(PointerPhase::Up(primary).at(id, [x + 10.0, y]), false);
            assert_eq!(width(&ui), 90.0);
        }
    }
}

#[test]
fn resetting_a_mounted_table_cancels_its_rust_divider_resize() {
    let source = SOURCE.replace(" &orders", "");
    let mut ui = Fixture::from_source(&source);
    let style = ui.tree.style(ui.divider).unwrap();
    ui.divider = ui.tree.spawn(NodeKind::Box, style);
    ui.tree.append_child(ui.id, ui.divider).unwrap();
    ui.tables
        .get_mut(ui.id)
        .unwrap()
        .table
        .set_columns([ColumnDef::new("name", 40.0)].into())
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])));
    let bounds = ui.tree.bounds(ui.divider).unwrap();
    let point = [bounds.x + 2.0, bounds.y + 2.0];
    let width = |ui: &Fixture| {
        ui.tables
            .get(ui.id)
            .unwrap()
            .table
            .column("name")
            .unwrap()
            .size
    };
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    assert!(
        ui.resize_input(PointerPhase::Down(button).at(pointer, point), true)
            .consumed
    );
    let outside = [point[0] + 24.0, point[1]];
    ui.resize_input(PointerPhase::Move([24.0, 0.0]).at(pointer, outside), false);
    assert_eq!(width(&ui), 64.0);

    ui.reset_state();
    assert_eq!(ui.tree.children(ui.mounted.root())[0], ui.id);
    assert_eq!(ui.tree.parent(ui.divider), Some(ui.id));
    assert!(ui.tree.pointer_capture(pointer).is_none());
    assert_eq!(width(&ui), 40.0);
    assert!(
        ui.resize_input(PointerPhase::Up(button).at(pointer, outside), false)
            .consumed
    );
    assert_eq!(width(&ui), 40.0);
}

#[test]
fn resetting_a_table_resets_all_cell_subtrees_before_restoring_focus() {
    use fret_core::{
        NodeStyle,
        behaviors::FocusRecovery,
        input::{CueId, CueSpec, CueTrigger, HapticKind},
    };

    let source = SOURCE.replace(" &orders", "").replace(
        "    Orders()",
        "    Orders()\n    frame &landing(focusable: true)",
    );
    let mut ui = Fixture::from_source(&source);
    let landing = ui.tree.children(ui.mounted.root())[1];
    let table = ui.tables.get_mut(ui.id).unwrap();
    table.table.set_rows(vec![Row::new("one")]).unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("value", 40.0),
        ])
        .unwrap();
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 100.0],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    let editors = ["name", "value"].map(|column| {
        let slot = table.cell_node(&cell("one", column)).unwrap();
        let editor = ui.tree.spawn(
            NodeKind::Text("original".into()),
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        ui.tree.append_child(slot, editor).unwrap();
        ui.tree.set_text_input(editor, Some(Default::default()));
        ui.tree.set_write_bindings(
            editor,
            &[(
                "value".into(),
                WriteBinding {
                    path: ui.store.path(column),
                    commit: CommitPolicy::Blur,
                },
            )],
        );
        editor
    });
    let [first, second] = editors;
    ui.tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(second),
        },
    );
    ui.tree.set_cue(
        second,
        CueTrigger::Focus,
        Some(CueSpec {
            cue: CueId("bounce".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );
    ui.tree.set_focus(Some(first));
    let _ = ui.tree.dispatch(
        ui.mounted.root(),
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    assert_eq!(
        ui.tree.kind(first),
        Some(&NodeKind::Text("original draft".into()))
    );
    ui.reload(&source);
    assert_eq!(ui.tree.focused(), Some(first));
    assert_eq!(
        ui.tree.kind(first),
        Some(&NodeKind::Text("original draft".into()))
    );

    ui.reset_state();
    assert_eq!(ui.tree.focused(), Some(landing));
    for editor in editors {
        assert_eq!(
            ui.tree.kind(editor),
            Some(&NodeKind::Text("original".into()))
        );
        assert!(!ui.tree.is_text_editing(editor));
    }
    assert!(ui.tree.pending_actions().is_empty());
    assert!(ui.tree.drain_cues().next().is_none());
}

fn row(key: &str) -> TableRowKey {
    TableRowKey::Data(key.into())
}

fn cell(row: &str, column: &str) -> CellKey {
    CellKey {
        row: row.into(),
        column: column.into(),
    }
}

fn layout_and_settle(tree: &mut UiTree, table: &mut MountedTable) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 120.0])));
    table.settle_focus(tree);
}

fn settle_and_audit(ui: &mut FretTester, table: &mut MountedTable) {
    ui.pump(Duration::ZERO).unwrap();
    table.settle_focus(&mut ui.tree);
    ui.assert_surface_invariants();
}

fn through_clip(tree: &UiTree, node: NodeId) -> Option<NodeId> {
    let clip = tree.parent(node)?;
    assert!(tree.style(clip).unwrap().clip_children);
    tree.parent(clip)
}

fn bind_wrapping_cell(tree: &mut UiTree, change: TableNodeChange<'_>, long_row: &str) {
    if let TableNodeChange::Cell(PoolChange::Bind { key, node, .. }) = change {
        let mut node = tree.node_mut(node).unwrap();
        let caption = if key.row.as_str() == long_row {
            "Alpha beta gamma delta epsilon zeta eta theta"
        } else {
            "ok"
        };
        node.set_text(caption).unwrap();
        let _ = node.apply_property("font-size", &12.into());
        let _ = node.apply_property("line-height", &20.into());
        let _ = node.apply_property("wrap", &true.into());
    }
}

fn naive_mounted_heights(
    tree: &UiTree,
    table: &MountedTable,
    window: &TableWindow,
    count: usize,
) -> Vec<f64> {
    let mut sizes = vec![20.0; count];
    for row in &window.rows {
        let TableRowKey::Data(key) = &row.row.key else {
            panic!("expected an ungrouped table");
        };
        let node = table.cell_node(&cell(key, "name")).unwrap();
        sizes[row.index] = f64::from(tree.local_bounds(node).unwrap().height);
    }
    sizes
}

#[test]
fn real_wrapping_cells_reflow_and_compensate_once_at_10k_and_100k() {
    for count in [10_000_usize, 100_000] {
        let (mut ui, mut tables, id) = Fixture::new().into_tester((120.0, 120.0));
        let table = tables.get_mut(id).unwrap();
        let anchor = count / 2;
        let anchor_key = row(&anchor.to_string());
        let long_row = (anchor - 1).to_string();
        table.table.set_row_height(20.0);
        table.table.set_measure_row_heights(true);
        table
            .table
            .set_columns(vec![ColumnDef::new("name", 48.0)])
            .unwrap();
        table
            .table
            .set_rows((0..count).map(|i| Row::new(i.to_string())).collect())
            .unwrap();
        let u = 3.0;
        let initial = anchor as f64 * 20.0 + u;
        let mut request = WindowRequest {
            viewport: [120.0, 61.0],
            scroll: [0.0, initial],
            overscan: [0, 1],
            ..Default::default()
        };
        let estimated = table.window(&ui.tree, request);
        table
            .reconcile_nodes(&mut ui.tree, &estimated, |tree, change| {
                bind_wrapping_cell(tree, change, &long_row);
            })
            .unwrap();
        assert!(!table.measure_resident_rows(&ui.tree));
        ui.layout();
        let narrow = naive_mounted_heights(&ui.tree, table, &estimated, count);
        assert!(
            narrow[anchor - 1] > 20.0,
            "wrapped cell must exceed the estimate"
        );
        let measured = table.window(&ui.tree, request);
        let narrow_offset = narrow[..anchor].iter().sum::<f64>() + u;
        assert_eq!(measured.content_size[1], narrow.iter().sum::<f64>());
        assert_eq!(measured.scroll[1], narrow_offset);
        assert_eq!(measured.scroll_delta[1], narrow_offset - initial);
        request.scroll = measured.scroll;
        table
            .reconcile_nodes(&mut ui.tree, &measured, |tree, change| {
                bind_wrapping_cell(tree, change, &long_row);
            })
            .unwrap();
        ui.layout();
        let anchor_node = table.row_node(&anchor_key).unwrap();
        let root_y = ui.tree.bounds(id).unwrap().y;
        assert_eq!(ui.tree.bounds(anchor_node).unwrap().y - root_y, -(u as f32));
        assert_eq!(
            ui.tree.style(id).unwrap().overflow_anchor,
            OverflowAnchor::None
        );
        assert_eq!(ui.tree.scroll_offset(id), [0.0; 2]);

        let old_width = table.row_measurement_token(&row(&long_row)).unwrap();
        assert!(table.table.set_column_size("name", 116.0));
        let reflow = table.window(&ui.tree, request);
        assert_eq!(reflow.scroll[1], initial);
        assert_eq!(reflow.content_size[1], count as f64 * 20.0);
        request.scroll = reflow.scroll;
        table
            .reconcile_nodes(&mut ui.tree, &reflow, |tree, change| {
                bind_wrapping_cell(tree, change, &long_row);
            })
            .unwrap();
        ui.layout();
        assert!(!table.report_row_height(&ui.tree, old_width, 200.0));
        let wide = naive_mounted_heights(&ui.tree, table, &reflow, count);
        assert!(wide[anchor - 1] < narrow[anchor - 1]);
        let remeasured = table.window(&ui.tree, request);
        let wide_offset = wide[..anchor].iter().sum::<f64>() + u;
        assert_eq!(remeasured.content_size[1], wide.iter().sum::<f64>());
        assert_eq!(remeasured.scroll[1], wide_offset);
        assert_eq!(remeasured.scroll_delta[1], wide_offset - initial);
        assert_eq!(table.row_node(&anchor_key), Some(anchor_node));
        let settled = table.window(
            &ui.tree,
            WindowRequest {
                scroll: remeasured.scroll,
                ..request
            },
        );
        assert_eq!(settled.scroll_delta, [0.0; 2]);
        assert!(settled.rows.len() <= 7);
    }
}

#[test]
fn deferred_heights_require_current_content_typography_and_occupancy() {
    let mut ui = Fixture::new();
    let table = ui.tables.get_mut(ui.id).unwrap();
    let a = row("a");
    let mut rows: Vec<_> = ["a", "b", "c"].map(Row::new).into();
    table.table.set_row_height(20.0);
    table.table.set_measure_row_heights(true);
    table.table.set_rows(rows.clone()).unwrap();
    let request = WindowRequest {
        viewport: [100.0, 20.0],
        ..Default::default()
    };
    let mount_window = |table: &mut MountedTable, tree: &mut UiTree, scroll| {
        let window = table.table.window_at(WindowRequest {
            scroll: [0.0, scroll],
            ..request
        });
        table.reconcile_nodes(tree, &window, |_, _| {}).unwrap();
        window
    };
    mount_window(table, &mut ui.tree, 0.0);
    let node = table.row_node(&a).unwrap();
    let old_content = table.row_measurement_token(&a).unwrap();
    assert!(table.report_row_height(&ui.tree, old_content.clone(), 30.0));
    assert_eq!(table.table.window(request).content_size[1], 70.0);
    rows[0].cells.insert("name".into(), "replacement".into());
    table.table.set_rows(rows).unwrap();
    let window = mount_window(table, &mut ui.tree, 0.0);
    assert_eq!(window.content_size[1], 60.0);
    assert_eq!(table.row_node(&a), Some(node));
    assert!(!table.report_row_height(&ui.tree, old_content, 90.0));

    let old_typography = table.row_measurement_token(&a).unwrap();
    table.table.invalidate_row_measurements();
    assert!(!table.report_row_height(&ui.tree, old_typography, 90.0));
    mount_window(table, &mut ui.tree, 0.0);
    let old_occupant = table.row_measurement_token(&a).unwrap();
    mount_window(table, &mut ui.tree, 20.0);
    assert_eq!(table.row_node(&row("b")), Some(node));
    assert!(!table.report_row_height(&ui.tree, old_occupant.clone(), 90.0));
    mount_window(table, &mut ui.tree, 0.0);
    let current = table.row_measurement_token(&a).unwrap();
    assert_eq!(table.row_node(&a), Some(node));
    assert_ne!(
        current.occupant_generation(),
        old_occupant.occupant_generation()
    );
    assert!(!table.report_row_height(&ui.tree, old_occupant, 90.0));
    assert!(!table.report_row_height(&ui.tree, current.clone(), f32::NAN));
    assert!(table.report_row_height(&ui.tree, current, 35.0));
    assert_eq!(table.table.window(request).content_size[1], 75.0);
}

#[test]
fn mounted_navigation_and_same_offset_user_scroll_precede_height_compensation() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table.table.set_row_height(20.0);
    table.table.set_measure_row_heights(true);
    table
        .table
        .set_rows(["a", "b", "c", "d", "e", "f", "g"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 40.0],
        scroll: [0.0, 22.0],
        overscan: [0, 1],
        ..Default::default()
    };
    let initial = table.window(&ui.tree, request);
    table
        .reconcile_nodes(&mut ui.tree, &initial, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert!(table.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, row("f"), &initial));
    let measurement = table.row_measurement_token(&row("a")).unwrap();
    assert!(table.report_row_height(&ui.tree, measurement, 45.0));
    let revealed = table.window(&ui.tree, request);
    assert_eq!(
        (revealed.scroll[1], revealed.scroll_delta[1]),
        (105.0, 83.0)
    );
    table
        .reconcile_nodes(&mut ui.tree, &revealed, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(ui.tree.focused(), table.row_node(&row("f")));
    assert_eq!(ui.tree.scroll_offset(ui.id), [0.0; 2]);

    assert!(table.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, row("a"), &revealed));
    assert!(table.table.resize_row("b", Some(27.0)));
    let explicit = table.window_at(
        &ui.tree,
        WindowRequest {
            scroll: revealed.scroll,
            ..request
        },
    );
    assert_eq!(explicit.scroll, revealed.scroll);
    assert_eq!(explicit.scroll_delta, [0.0; 2]);
    table
        .reconcile_nodes(&mut ui.tree, &explicit, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(table.take_scroll_offsets_in(&ui.tree), None);
}

#[test]
fn center_overscan_cannot_hit_pinned_columns_or_the_sticky_header() {
    let mut ui = Fixture::new();
    let table = ui.tables.get_mut(ui.id).unwrap();
    let mut left = ColumnDef::new("left", 20.0);
    left.pin = ColumnPin::Left;
    let mut right = ColumnDef::new("right", 20.0);
    right.pin = ColumnPin::Right;
    table
        .table
        .set_columns(vec![left, ColumnDef::new("center", 160.0), right])
        .unwrap();
    table
        .table
        .set_rows(["a", "b", "c", "d", "e", "f"].map(Row::new).into())
        .unwrap();
    table.table.set_group_by(Some("group".into()));
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 31.5],
        scroll: [30.0, 15.5],
        sticky_groups: true,
        overscan: [1, 1],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 120.0])));
    let bounds = ui.tree.bounds(ui.id).unwrap();
    let hit = |x, y| {
        ui.tree
            .hit_test(ui.mounted.root(), [bounds.x + x, bounds.y + y])
    };
    let sticky = window.rows.iter().find(|row| row.sticky).unwrap();
    assert_eq!(hit(90.0, 1.0), table.row_node(&sticky.row.key));
    let data = window
        .rows
        .iter()
        .find(|row| row.y <= 13.0 && row.y + row.height > 13.0)
        .unwrap();
    let TableRowKey::Data(key) = &data.row.key else {
        panic!("expected data below the sticky header");
    };
    assert_eq!(hit(10.0, 13.0), table.cell_node(&cell(key, "left")));
    assert_eq!(hit(60.0, 13.0), table.cell_node(&cell(key, "center")));
    assert_eq!(hit(110.0, 13.0), table.cell_node(&cell(key, "right")));
}

#[test]
fn sticky_header_reveal_clears_the_row_in_one_scroll() {
    let (mut ui, mut tables, id) =
        Fixture::from_source(&SOURCE.replace("h: 120px", "h: 60px")).into_tester((120.0, 60.0));
    let surface = ui.root();
    let table = tables.get_mut(id).unwrap();
    table.table.set_row_height(20.0);
    table
        .table
        .set_rows(["a", "b", "c", "d", "e", "f", "g"].map(Row::new).into())
        .unwrap();
    table.table.set_group_by(Some("group".into()));
    let request = WindowRequest {
        viewport: [120.0, 60.0],
        scroll: [0.0, 80.0],
        sticky_groups: true,
        ..Default::default()
    };
    let window = table.table.window(request);
    assert_eq!(
        window.rows.iter().find(|row| row.sticky).unwrap().height,
        20.0
    );
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    let target = table.row_node(&row("d")).unwrap();
    let root = ui.tree.bounds(id).unwrap();
    assert_eq!(ui.tree.bounds(target).unwrap().y, root.y);
    assert_ne!(
        ui.tree.hit_test(surface, [root.x + 10.0, root.y + 10.0]),
        Some(target)
    );

    assert!(table.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, row("d"), &window));
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(id));
    assert_eq!(ui.tree.semantic_node(id).unwrap().active_descendant, None);
    assert_eq!(table.take_scroll_request_in(&ui.tree), Some(60.0));
    let revealed = table.table.window(WindowRequest {
        scroll: [0.0, 60.0],
        ..request
    });
    assert_eq!(revealed.scroll, [0.0, 60.0]);
    table
        .reconcile_nodes(&mut ui.tree, &revealed, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(target));
    assert_eq!(
        ui.tree.semantic_node(id).unwrap().active_descendant,
        Some(target)
    );
    assert_eq!(ui.tree.bounds(target).unwrap().y - root.y, 20.0);
    assert_eq!(
        ui.tree.hit_test(surface, [root.x + 10.0, root.y + 30.0]),
        Some(target)
    );
    assert_eq!(table.take_scroll_request_in(&ui.tree), None);

    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(id));
    assert_eq!(table.row_node(&row("d")), Some(target));
    assert_eq!(ui.tree.semantic_node(id).unwrap().active_descendant, None);
    assert_eq!(table.take_scroll_request_in(&ui.tree), None);

    table
        .reconcile_nodes(&mut ui.tree, &revealed, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(target));
    assert!(table.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, row("g"), &revealed));
    let scroll = table.take_scroll_offsets_in(&ui.tree).unwrap();
    assert_eq!(scroll, [0.0, 100.0]);
    let end = table.table.window(WindowRequest { scroll, ..request });
    table
        .reconcile_nodes(&mut ui.tree, &end, |_, _| {})
        .unwrap();
    settle_and_audit(&mut ui, table);
    let last = table.row_node(&row("g")).unwrap();
    assert_eq!(ui.tree.focused(), Some(last));
    assert_eq!(ui.tree.bounds(last).unwrap().y - root.y, 40.0);
    assert_eq!(table.take_scroll_offsets_in(&ui.tree), None);
}

#[test]
fn center_cell_focus_waits_for_clearance_from_both_frozen_edges() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    let mut leading = ColumnDef::new("leading", 15.0);
    leading.pin = ColumnPin::Left;
    let mut trailing = ColumnDef::new("trailing", 25.0);
    trailing.pin = ColumnPin::Right;
    let mut columns = vec![leading, trailing];
    columns.extend(["c0", "c1", "c2", "c3", "c4"].map(|key| ColumnDef::new(key, 20.0)));
    table.table.set_columns(columns).unwrap();
    table.table.set_rows(vec![Row::new("row")]).unwrap();
    let request = WindowRequest {
        viewport: [80.0, 10.5],
        scroll: [30.0, 0.0],
        ..Default::default()
    };
    for (from, direction, target, origin, expected) in [
        ("c2", NavDirection::Left, "c1", 30.0, 20.0),
        ("c2", NavDirection::Right, "c3", 30.0, 40.0),
        ("c3", NavDirection::Right, "c4", 50.0, 60.0),
    ] {
        let window = table.table.window(WindowRequest {
            scroll: [origin, 0.0],
            ..request
        });
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        assert_eq!(window.column_clip(ColumnPin::None), 15.0..55.0);
        assert!(
            ui.tree
                .set_focus_in(surface, table.cell_node(&cell("row", from)).unwrap())
        );
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(direction), Modifiers::default()),
            repeat: false,
        };
        assert!(table.handle_row_key(&mut ui.tree, &window, &event));
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        assert_eq!(ui.tree.focused(), Some(ui.id));
        let scroll = table.take_scroll_offsets_in(&ui.tree).unwrap();
        assert_eq!(scroll, [expected, 0.0]);
        let revealed = table.table.window(WindowRequest { scroll, ..request });
        table
            .reconcile_nodes(&mut ui.tree, &revealed, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        let focused = table.cell_node(&cell("row", target)).unwrap();
        assert_eq!(ui.tree.focused(), Some(focused));
        let root = ui.tree.bounds(ui.id).unwrap();
        let bounds = ui.tree.bounds(focused).unwrap();
        assert!(bounds.x >= root.x + 15.0 && bounds.x + bounds.width <= root.x + 55.0);
        assert_eq!(table.take_scroll_offsets_in(&ui.tree), None);
    }
}

#[test]
fn accessible_actions_expand_rows_and_keyboard_reveals_unrealized_rows() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    let mut child = Row::new("child");
    child.parent = Some("parent".into());
    table
        .table
        .set_rows(vec![Row::new("parent"), child, Row::new("last")])
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 10.5],
        ..Default::default()
    };
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    let parent = table.row_node(&row("parent")).unwrap();
    assert!(!table.handle_row_action(
        &ui.tree,
        surface,
        SemanticActionRequest::new(&ui.tree, parent, SemanticsActions::COLLAPSE, None),
    ));
    assert!(table.handle_row_action(
        &ui.tree,
        surface,
        SemanticActionRequest::new(&ui.tree, parent, SemanticsActions::EXPAND, None),
    ));
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 120.0])));
    ui.tree.set_focus(Some(parent));
    assert!(table.row_node(&row("child")).is_none());
    let down = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Down), Modifiers::default()),
        repeat: false,
    };
    assert!(table.handle_row_key(&mut ui.tree, &window, &down));
    let scroll = table.take_scroll_request().unwrap();
    assert_eq!(scroll, 10.5);
    let window = table.table.window(WindowRequest {
        scroll: [0.0, scroll],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    assert_ne!(ui.tree.focused(), table.row_node(&row("child")));
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(ui.tree.focused(), table.row_node(&row("child")));
    assert!(table.table.row_selection().contains("child"));
}

#[test]
fn focus_requests_are_independent_by_seat_and_revoke_on_filter_aba() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["a", "b", "c", "d"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 21.0],
        ..Default::default()
    };
    let initial = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &initial, |_, _| {})
        .unwrap();
    let start = table.row_node(&row("a")).unwrap();
    let secondary = SeatId(1);
    assert!(ui.tree.set_focus_for_seat(surface, SeatId::PRIMARY, start));
    assert!(ui.tree.set_focus_for_seat(surface, secondary, start));
    assert!(table.focus_item(&mut ui.tree, surface, SeatId::PRIMARY, row("c"), &initial));
    assert!(table.focus_item(&mut ui.tree, surface, secondary, row("d"), &initial));
    assert!(ui.tree.set_focus_for_seat(surface, SeatId::PRIMARY, start));
    let reveal = table.take_scroll_request().unwrap();
    let last_page = table.table.window(WindowRequest {
        scroll: [0.0, reveal],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &last_page, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_ne!(ui.tree.focused(), table.row_node(&row("c")));
    assert_eq!(
        ui.tree.focused_for_seat(secondary),
        table.row_node(&row("d"))
    );

    assert!(table.focus_item(&mut ui.tree, surface, secondary, row("a"), &last_page));
    table.table.set_filters(vec![Filter::Equals {
        column: "missing".into(),
        value: UiValue::Bool(true),
    }]);
    table.table.set_filters(Vec::new());
    let restored = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &restored, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_ne!(
        ui.tree.focused_for_seat(secondary),
        table.row_node(&row("a"))
    );
    assert!(table.take_scroll_request().is_none());
}

#[test]
fn passive_row_recycling_restores_the_logical_focus_and_arrows_reveal_from_it() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["a", "b", "c", "d"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 10.5],
        ..Default::default()
    };
    let show = |tree: &mut UiTree, table: &mut MountedTable, scroll| {
        let window = table.table.window(WindowRequest { scroll, ..request });
        table.reconcile_nodes(tree, &window, |_, _| {}).unwrap();
        layout_and_settle(tree, table);
        window
    };
    show(&mut ui.tree, table, [0.0, 0.0]);
    let a = table.row_node(&row("a")).unwrap();
    assert!(ui.tree.set_focus_in(surface, a));
    show(&mut ui.tree, table, [0.0, 21.0]);
    assert!(table.row_node(&row("a")).is_none());
    assert_eq!(ui.tree.focused(), Some(ui.id));
    assert_eq!(
        ui.tree.semantic_node(ui.id).unwrap().active_descendant,
        None
    );
    assert_eq!(table.take_scroll_request_in(&ui.tree), None);

    show(&mut ui.tree, table, [0.0, 0.0]);
    let a = table.row_node(&row("a"));
    assert_eq!(ui.tree.focused(), a);
    assert_eq!(ui.tree.semantic_node(ui.id).unwrap().active_descendant, a);

    let away = show(&mut ui.tree, table, [0.0, 21.0]);
    let down = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Down), Modifiers::default()),
        repeat: false,
    };
    assert!(table.handle_row_key(&mut ui.tree, &away, &down));
    let scroll = table.take_scroll_request_in(&ui.tree).unwrap();
    assert_eq!(scroll, 10.5);
    show(&mut ui.tree, table, [0.0, scroll]);
    assert_eq!(ui.tree.focused(), table.row_node(&row("b")));

    show(&mut ui.tree, table, [0.0, 21.0]);
    assert_eq!(ui.tree.focused(), Some(ui.id));
    let outside = ui
        .tree
        .spawn_child(surface, NodeKind::Box, Default::default())
        .unwrap();
    ui.tree
        .set_control_focus_mode(outside, Some(fret_core::FocusMode::All));
    assert!(ui.tree.set_focus_in(surface, outside));
    show(&mut ui.tree, table, [0.0, 10.5]);
    assert_eq!(ui.tree.focused(), Some(outside));
    assert_eq!(
        ui.tree.semantic_node(ui.id).unwrap().active_descendant,
        None
    );
}

#[test]
fn recycled_row_occupants_reject_stale_selection_and_focus_across_aba() {
    let (mut ui, mut tables, id) = Fixture::new().into_tester((120.0, 120.0));
    let surface = ui.root();
    let seat = SeatId::PRIMARY;
    let table = tables.get_mut(id).unwrap();
    table
        .table
        .set_rows(vec![Row::new("A"), Row::new("B")])
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 10.5],
        ..Default::default()
    };
    let a = table.table.window(request);
    table.reconcile_nodes(&mut ui.tree, &a, |_, _| {}).unwrap();
    settle_and_audit(&mut ui, table);
    let key = row("A");
    let first = table.row_slot_token(&key).unwrap();
    let node = first.occupant().node;
    let action = SemanticActionRequest::new(&ui.tree, node, SemanticsActions::ACTIVATE, None);
    assert_eq!(table.resolve_row_slot(&ui.tree, &key, first), Some(node));
    assert!(table.select_row_slot(&ui.tree, surface, seat, first, Modifiers::default()));
    assert!(ui.tree.set_focus_in(surface, node));

    let b = table.table.window(WindowRequest {
        scroll: [0.0, 10.5],
        ..request
    });
    table.reconcile_nodes(&mut ui.tree, &b, |_, _| {}).unwrap();
    settle_and_audit(&mut ui, table);
    let second = table.row_slot_token(&row("B")).unwrap();
    assert_eq!(second.occupant().node, node);
    assert_ne!(first.occupant().epoch, second.occupant().epoch);
    assert!(!first.occupant().is_live_in(&ui.tree));
    assert_eq!(ui.tree.focused(), Some(id));
    assert_eq!(ui.tree.semantic_node(id).unwrap().active_descendant, None);
    assert!(table.take_scroll_offsets_in(&ui.tree).is_none());
    assert!(!table.select_row_slot(&ui.tree, surface, seat, first, Modifiers::default()));
    assert!(!table.handle_row_action(&ui.tree, surface, action));
    assert!(table.table.row_selection().contains("A"));
    assert!(!table.table.row_selection().contains("B"));
    assert!(!ui.tree.pseudo_state(node).contains(PseudoState::SELECTED));

    table.reconcile_nodes(&mut ui.tree, &a, |_, _| {}).unwrap();
    assert_eq!(ui.tree.focused(), Some(id));
    let third = table.row_slot_token(&key).unwrap();
    assert_eq!(third.occupant().node, node);
    assert_ne!(third.occupant().epoch, first.occupant().epoch);
    assert_ne!(third.occupant().epoch, second.occupant().epoch);
    assert_eq!(table.resolve_row_slot(&ui.tree, &key, first), None);
    assert_eq!(table.resolve_row_slot(&ui.tree, &key, third), Some(node));
    assert!(!table.select_row_slot(&ui.tree, surface, seat, first, Modifiers::default()));
    assert!(!table.select_row_slot(&ui.tree, surface, seat, second, Modifiers::default()));
    assert!(!table.handle_row_action(&ui.tree, surface, action));
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(node));
    assert_eq!(
        ui.tree.semantic_node(id).unwrap().active_descendant,
        Some(node)
    );
    assert!(ui.tree.pseudo_state(node).contains(PseudoState::SELECTED));

    // Retire a staged slot before the post-layout focus commit.
    table.reconcile_nodes(&mut ui.tree, &b, |_, _| {}).unwrap();
    settle_and_audit(&mut ui, table);
    table.reconcile_nodes(&mut ui.tree, &a, |_, _| {}).unwrap();
    let staged = table.row_slot_token(&key).unwrap();
    assert!(ui.tree.retire_occupant(node).is_some());
    assert!(!staged.occupant().is_live_in(&ui.tree));
    settle_and_audit(&mut ui, table);
    assert_eq!(ui.tree.focused(), Some(id));
    assert_eq!(ui.tree.semantic_node(id).unwrap().active_descendant, None);
    assert!(!table.select_row_slot(&ui.tree, surface, seat, staged, Modifiers::default()));
}

#[test]
fn native_cell_activation_selects_only_a_live_cell_occupant() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 100.0)])
        .unwrap();
    table
        .table
        .set_rows(["A", "B"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 10.5],
        ..Default::default()
    };
    let cell = |row: &str| CellKey {
        row: row.into(),
        column: "name".into(),
    };
    let first = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &first, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let node = table.cell_node(&cell("A")).unwrap();
    let original = SemanticActionRequest::new(&ui.tree, node, SemanticsActions::ACTIVATE, None);
    assert!(
        ui.tree
            .semantic_action_allowed(surface, node, original.action)
    );
    assert!(table.handle_row_action(&ui.tree, surface, original));
    assert!(table.table.cell_selected("A", "name"));
    assert!(table.table.row_selection().is_empty());
    table
        .reconcile_nodes(&mut ui.tree, &first, |_, _| {})
        .unwrap();
    assert!(
        ui.tree
            .semantic_flags(node)
            .contains(SemanticsFlags::SELECTED)
    );

    let second = table.table.window(WindowRequest {
        scroll: [0.0, 10.5],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &second, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(table.cell_node(&cell("B")), Some(node));
    assert_ne!(ui.tree.semantics_id(node), original.semantics_id);
    assert!(!table.handle_row_action(&ui.tree, surface, original));
    assert!(table.table.cell_selected("A", "name"));
    let current = SemanticActionRequest::new(&ui.tree, node, SemanticsActions::ACTIVATE, None);
    ui.tree.set_pseudo_state(node, PseudoState::DISABLED, true);
    assert!(!table.handle_row_action(&ui.tree, surface, current));
    ui.tree.set_pseudo_state(node, PseudoState::DISABLED, false);
    assert!(table.handle_row_action(&ui.tree, surface, current));
    assert_eq!(
        table.table.selected_cells().collect::<Vec<_>>(),
        [("B", "name")]
    );
}

#[test]
fn seats_extend_from_independent_anchors_and_skip_live_disabled_rows() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    table
        .table
        .set_rows(["A", "B", "C", "D"].map(Row::new).into())
        .unwrap();
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 42.0],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let [a, b, c, d] = ["A", "B", "C", "D"].map(|key| table.row_node(&row(key)).unwrap());
    let primary = SeatId::PRIMARY;
    let secondary = SeatId(1);
    for (seat, key, node) in [(primary, "A", a), (secondary, "D", d)] {
        assert!(ui.tree.set_focus_for_seat(surface, seat, node));
        assert!(table.select_row_slot(
            &ui.tree,
            surface,
            seat,
            table.row_slot_token(&row(key)).unwrap(),
            Modifiers::default(),
        ));
    }
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let key = |direction| InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Arrow(direction), shift),
        repeat: false,
    };
    let selected = |table: &MountedTable| {
        let mut keys: Vec<_> = table
            .table
            .row_selection()
            .iter()
            .map(ToString::to_string)
            .collect();
        keys.sort();
        keys
    };
    assert!(table.handle_row_key_for_seat(
        &mut ui.tree,
        &window,
        primary,
        &key(NavDirection::Down)
    ));
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(selected(table), ["A", "B"]);
    assert_eq!(ui.tree.focused_for_seat(primary), Some(b));

    assert!(table.handle_row_key_for_seat(
        &mut ui.tree,
        &window,
        secondary,
        &key(NavDirection::Up)
    ));
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(selected(table), ["C", "D"]);
    assert_eq!(ui.tree.focused_for_seat(secondary), Some(c));

    // Change eligibility after the anchors are established, without a model update.
    assert!(ui.tree.set_focus_for_seat(surface, primary, a));
    ui.tree.set_pseudo_state(b, PseudoState::DISABLED, true);
    assert!(table.handle_row_key_for_seat(
        &mut ui.tree,
        &window,
        primary,
        &key(NavDirection::Down)
    ));
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(selected(table), ["A", "C"]);
    assert_eq!(ui.tree.focused_for_seat(primary), Some(c));
    assert!(!ui.tree.pseudo_state(b).contains(PseudoState::SELECTED));
    assert!(
        !ui.tree
            .semantic_node(b)
            .unwrap()
            .flags
            .contains(SemanticsFlags::SELECTED)
    );
    assert!(!table.select_row_slot(
        &ui.tree,
        surface,
        primary,
        table.row_slot_token(&row("B")).unwrap(),
        shift
    ));
    assert!(!table.handle_row_action(
        &ui.tree,
        surface,
        SemanticActionRequest::new(&ui.tree, b, SemanticsActions::ACTIVATE, None)
    ));

    let selection = table.table.row_selection();
    assert_eq!(
        selection.cursor(primary).unwrap().anchor.as_deref(),
        Some("A")
    );
    assert_eq!(
        selection.cursor(secondary).unwrap().anchor.as_deref(),
        Some("D")
    );
    assert!(table.handle_row_key_for_seat(
        &mut ui.tree,
        &window,
        secondary,
        &key(NavDirection::Up)
    ));
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(selected(table), ["A", "C", "D"]);
    assert_eq!(ui.tree.focused_for_seat(secondary), Some(a));
}

#[test]
fn million_rows_keep_reconciliation_and_nearby_navigation_window_bounded() {
    let (mut ui, mut tables, id) = Fixture::new().into_tester((120.0, 120.0));
    let surface = ui.root();
    let table = tables.get_mut(id).unwrap();
    const ROWS: usize = 1_000_000;
    table
        .table
        .set_rows((0..ROWS).map(|index| Row::new(index.to_string())).collect())
        .unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("value", 40.0),
        ])
        .unwrap();
    table.table.set_row_height(20.0);
    table.table.resize_row("0", Some(21.0));
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Single);
    let request = WindowRequest {
        viewport: [120.0, 60.0],
        overscan: [0, 1],
        ..Default::default()
    };
    for index in [0, 500_000, 999_990, 2, 999_995] {
        let offset = index as f64 * 20.0 + f64::from(index != 0);
        let window = table.table.window(WindowRequest {
            scroll: [0.0, offset],
            ..request
        });
        assert_eq!(window.row_count(), ROWS);
        assert_eq!(window.content_size[1], 20_000_001.0);
        assert!(window.rows.len() <= 5);
        let mut changes = 0;
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| changes += 1)
            .unwrap();
        let frame = ui.pump(Duration::ZERO).unwrap();
        table.settle_focus(&mut ui.tree);
        assert!(changes <= 30, "{changes} changes");
        assert!(frame.stats.live_nodes <= 32, "{:?}", frame.stats);
        assert!(frame.stats.spawned <= 32 && frame.stats.removed <= 32);
        let first = index.to_string();
        let second = (index + 1).to_string();
        let token = table.row_slot_token(&row(&first)).unwrap();
        assert!(table.select_row_slot(
            &ui.tree,
            surface,
            SeatId::PRIMARY,
            token,
            Modifiers::default()
        ));
        assert!(ui.tree.set_focus_in(surface, token.occupant().node));
        assert!(table.handle_row_key(
            &mut ui.tree,
            &window,
            &InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    KeyCode::Arrow(NavDirection::Down),
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    }
                ),
                repeat: false,
            }
        ));
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {
                panic!("unchanged window rebound a slot")
            })
            .unwrap();
        let frame = ui.pump(Duration::ZERO).unwrap();
        table.settle_focus(&mut ui.tree);
        assert_eq!(frame.stats.spawned, 0);
        assert_eq!(frame.stats.removed, 0);
        assert_eq!(ui.tree.focused(), table.row_node(&row(&second)));
        assert_eq!(table.table.row_selection().len(), 2);
        assert!(table.table.row_selection().contains(first.as_str()));
        assert!(table.table.row_selection().contains(second.as_str()));
    }
}

#[test]
fn horizontal_cell_navigation_skips_disabled_cells_in_both_directions() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table.table.set_rows(vec![Row::new("a")]).unwrap();
    table
        .table
        .set_columns(
            ["first", "second", "third"]
                .map(|key| ColumnDef::new(key, 40.0))
                .into(),
        )
        .unwrap();
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 24.0],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let [first, second, third] =
        ["first", "second", "third"].map(|column| table.cell_node(&cell("a", column)).unwrap());
    assert!(
        ui.tree
            .node_mut(second)
            .unwrap()
            .apply_property("disabled", &true.into())
    );
    assert!(ui.tree.set_focus_in(surface, first));
    for (direction, expected) in [(NavDirection::Right, third), (NavDirection::Left, first)] {
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(direction), Modifiers::default()),
            repeat: false,
        };
        assert!(table.handle_row_key(&mut ui.tree, &window, &event));
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        assert_eq!(ui.tree.focused(), Some(expected));
    }
}

#[test]
fn disabled_rows_and_cells_survive_a_filter_round_trip_offscreen() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    let mut start = Row::new("start");
    start.cells.insert("flag".into(), true.into());
    table
        .table
        .set_rows(vec![
            start,
            Row::new("disabled-row"),
            Row::new("disabled-cell"),
            Row::new("live"),
        ])
        .unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("flag", 40.0)])
        .unwrap();
    table.table.set_row_height(20.0);
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    let show = |tree: &mut UiTree, table: &mut MountedTable, height| {
        let window = table.table.window(WindowRequest {
            viewport: [120.0, height],
            ..Default::default()
        });
        table.reconcile_nodes(tree, &window, |_, _| {}).unwrap();
        layout_and_settle(tree, table);
        window
    };
    show(&mut ui.tree, table, 80.0);
    ui.tree.set_pseudo_state(
        table.row_node(&row("disabled-row")).unwrap(),
        PseudoState::DISABLED,
        true,
    );
    ui.tree.set_pseudo_state(
        table.cell_node(&cell("disabled-cell", "flag")).unwrap(),
        PseudoState::DISABLED,
        true,
    );
    table.table.set_filters(vec![Filter::Equals {
        column: "flag".into(),
        value: true.into(),
    }]);
    show(&mut ui.tree, table, 20.0);
    table.table.set_filters(Vec::new());
    let window = show(&mut ui.tree, table, 20.0);
    assert!(table.row_node(&row("disabled-row")).is_none());
    assert!(table.cell_node(&cell("disabled-cell", "flag")).is_none());
    assert!(
        ui.tree
            .set_focus_in(surface, table.row_node(&row("start")).unwrap())
    );
    let select_all = InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Character("a".into()),
            ui.tree.shortcut_platform().primary_modifiers(),
        ),
        repeat: false,
    };
    assert!(table.handle_row_key(&mut ui.tree, &window, &select_all));
    assert_eq!(table.table.row_selection().len(), 3);
    assert!(!table.table.row_selection().contains("disabled-row"));
    assert!(
        ui.tree
            .set_focus_in(surface, table.cell_node(&cell("start", "flag")).unwrap())
    );
    assert!(table.handle_row_key(
        &mut ui.tree,
        &window,
        &InputEvent::Navigate {
            direction: NavDirection::Down,
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        }
    ));
    let scroll = table.take_scroll_offsets_in(&ui.tree).unwrap();
    assert_eq!(scroll[1], 60.0);

    table.table.refresh_bindings();
    let window = show(&mut ui.tree, table, 20.0);
    assert!(
        ui.tree
            .set_focus_in(surface, table.row_node(&row("start")).unwrap())
    );
    assert!(table.handle_row_key(&mut ui.tree, &window, &select_all));
    assert_eq!(table.table.row_selection().len(), 4);
}

#[test]
fn rtl_columns_preserve_pins_and_navigate_by_physical_position() {
    let (mut ui, mut tables, id) = Fixture::new().into_tester((120.0, 120.0));
    let surface = ui.root();
    let table = tables.get_mut(id).unwrap();
    table.table.set_rows(vec![Row::new("entry")]).unwrap();
    table
        .table
        .set_columns(
            [
                ("left", 20.0),
                ("first", 30.0),
                ("second", 40.0),
                ("right", 30.0),
            ]
            .map(|(key, width)| ColumnDef::new(key, width))
            .into(),
        )
        .unwrap();
    table.table.set_column_pin("left", ColumnPin::Left);
    table.table.set_column_pin("right", ColumnPin::Right);
    let request = WindowRequest {
        viewport: [120.0, 24.0],
        ..Default::default()
    };
    let original = table.table.window(request);
    assert!(
        ui.tree
            .node_mut(id)
            .unwrap()
            .apply_property("direction", &UiValue::from("rtl"))
    );
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 120.0])));
    table
        .reconcile_nodes(&mut ui.tree, &original, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let node = |table: &MountedTable, column| table.cell_node(&cell("entry", column)).unwrap();
    let positions = [
        ("left", 0.0),
        ("first", 60.0),
        ("second", 20.0),
        ("right", 90.0),
    ];
    for (column, x) in positions {
        let bounds = ui.tree.bounds(node(table, column)).unwrap();
        assert_eq!(bounds.x - ui.tree.bounds(id).unwrap().x, x);
    }
    let rtl = table.window(&ui.tree, request);
    for (column, (key, x)) in rtl.columns.iter().zip(positions) {
        assert_eq!((column.key.as_str(), column.x), (key, f64::from(x)));
    }
    let seat = SeatId(6);
    assert!(
        ui.tree
            .set_focus_for_seat(surface, seat, node(table, "right"))
    );
    for (direction, expected) in [
        (NavDirection::Left, "first"),
        (NavDirection::Left, "second"),
        (NavDirection::Left, "left"),
        (NavDirection::Right, "second"),
    ] {
        assert!(table.handle_row_key(
            &mut ui.tree,
            &rtl,
            &InputEvent::Navigate {
                direction,
                seat,
                device: ActiveInputDevice::Gamepad,
            }
        ));
        table
            .reconcile_nodes(&mut ui.tree, &rtl, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        assert_eq!(ui.tree.focused_for_seat(seat), Some(node(table, expected)));
    }
    assert!(table.handle_row_key(
        &mut ui.tree,
        &rtl,
        &InputEvent::Confirm {
            seat,
            device: ActiveInputDevice::Gamepad
        }
    ));
    assert_eq!(
        table.table.selected_cells().collect::<Vec<_>>(),
        [("entry", "second")]
    );

    let clipped = table.window(
        &ui.tree,
        WindowRequest {
            viewport: [50.0, 24.0],
            ..request
        },
    );
    table
        .reconcile_nodes(&mut ui.tree, &clipped, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert!(
        ui.tree
            .set_focus_for_seat(surface, seat, node(table, "left"))
    );
    assert!(table.handle_row_key(
        &mut ui.tree,
        &clipped,
        &InputEvent::Navigate {
            direction: NavDirection::Right,
            seat,
            device: ActiveInputDevice::Gamepad,
        }
    ));
    assert_eq!(
        table.take_scroll_offsets_in(&ui.tree).unwrap()[0],
        clipped.scroll[0]
    );
    table
        .reconcile_nodes(&mut ui.tree, &clipped, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(ui.tree.focused_for_seat(seat), Some(node(table, "right")));
}

#[test]
fn marquee_preview_cancels_when_the_pointer_device_changes_seats() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["one", "two", "three"].map(Row::new).into())
        .unwrap();
    table.table.set_row_height(24.0);
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Single);
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 120.0],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let device = InputDeviceId(11);
    let send = |tree: &mut UiTree, table: &mut MountedTable, event: InputEvent| {
        let mut response = tree.dispatch_with_pointer_options(
            surface,
            event.clone(),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
        table.handle_input(tree, &event, &mut response);
    };
    let mouse = PointerId::Mouse;
    send(
        &mut ui.tree,
        table,
        PointerPhase::Down(PointerButton::Primary).at(mouse, [20.0, 6.0]),
    );
    send(
        &mut ui.tree,
        table,
        PointerPhase::Move([0.0, 48.0]).at(mouse, [20.0, 54.0]),
    );
    assert!(table.marquee().is_some());
    assert!(!table.table.row_selection().is_empty());
    ui.tree.set_pointer_device_seat(device, SeatId(8));
    send(
        &mut ui.tree,
        table,
        PointerPhase::Up(PointerButton::Primary).at(mouse, [20.0, 54.0]),
    );
    assert!(table.marquee().is_none());
    assert!(table.table.row_selection().is_empty());
    assert!(ui.tree.pointer_capture_for_device(device, mouse).is_none());
}

#[test]
fn virtual_cell_paging_reveals_the_same_column_and_extends_from_the_shift_anchor() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["a", "b", "c", "d", "e", "f"].map(Row::new).into())
        .unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("value", 40.0),
        ])
        .unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    table.table.set_group_by(Some("group".into()));
    assert!(table.table.set_row_height(20.0));
    for (key, height) in [("b", 25.0), ("c", 10.0), ("d", 5.0)] {
        assert!(table.table.resize_row(key, Some(height)));
    }
    let request = WindowRequest {
        viewport: [80.0, 60.0],
        overscan: [0, 1],
        sticky_groups: true,
        ..Default::default()
    };
    let show = |tree: &mut UiTree, table: &mut MountedTable, scroll| {
        let window = table.table.window(WindowRequest { scroll, ..request });
        table
            .reconcile_nodes(tree, &window, |tree, change| {
                let (node, disabled) = match change {
                    TableNodeChange::Row(PoolChange::Bind { key, node, .. }) => {
                        (node, key == &row("b"))
                    }
                    TableNodeChange::Cell(PoolChange::Bind { key, node, .. }) => {
                        (node, key == &cell("c", "value"))
                    }
                    _ => return,
                };
                let _ = tree
                    .node_mut(node)
                    .unwrap()
                    .apply_property("disabled", &disabled.into());
            })
            .unwrap();
        layout_and_settle(tree, table);
        window
    };
    let mut window = show(&mut ui.tree, table, [0.0, 0.0]);
    assert!(window.rows.iter().any(|row| row.sticky));
    assert!(table.cell_node(&cell("d", "value")).is_none());
    for disabled in [
        table.row_node(&row("b")),
        table.cell_node(&cell("c", "value")),
    ] {
        assert!(
            ui.tree
                .semantic_flags(disabled.unwrap())
                .contains(SemanticsFlags::DISABLED)
        );
    }
    assert!(
        ui.tree
            .set_focus_in(surface, table.cell_node(&cell("a", "value")).unwrap())
    );

    for (key, shift, target, offset, selected) in [
        (KeyCode::PageDown, false, "d", 20.0, &[][..]),
        (KeyCode::PageUp, false, "a", 0.0, &[][..]),
        (KeyCode::PageDown, true, "d", 20.0, &["a", "d"][..]),
        (KeyCode::PageUp, true, "a", 0.0, &["a"][..]),
    ] {
        assert!(table.handle_row_key(
            &mut ui.tree,
            &window,
            &InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    key,
                    Modifiers {
                        shift,
                        ..Default::default()
                    }
                ),
                repeat: false,
            }
        ));
        assert_eq!(ui.tree.focused(), Some(ui.id));
        let scroll = table.take_scroll_offsets_in(&ui.tree).unwrap();
        assert_eq!(scroll, [0.0, offset]);
        window = show(&mut ui.tree, table, scroll);
        let focused = table.cell_node(&cell(target, "value")).unwrap();
        assert_eq!(ui.tree.focused(), Some(focused));
        assert_eq!(
            ui.tree.semantic_node(ui.id).unwrap().active_descendant,
            Some(focused)
        );
        let mut selection: Vec<_> = table.table.selected_cells().collect();
        selection.sort_unstable();
        assert_eq!(
            selection,
            selected
                .iter()
                .map(|&row| (row, "value"))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn shift_ranges_skip_recycled_disabled_rows_and_cells_until_enabled() {
    for select_cells in [false, true] {
        let mut ui = Fixture::new();
        let surface = ui.mounted.root();
        let table = ui.tables.get_mut(ui.id).unwrap();
        table
            .table
            .set_rows(["a", "b", "c", "d"].map(Row::new).into())
            .unwrap();
        table
            .table
            .set_columns(vec![ColumnDef::new("value", 40.0)])
            .unwrap();
        table
            .table
            .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
        assert!(table.table.set_row_height(20.0));
        let show = |tree: &mut UiTree, table: &mut MountedTable, offset, height| {
            let window = table.table.window(WindowRequest {
                viewport: [40.0, height],
                scroll: [0.0, offset],
                overscan: [0, 0],
                ..Default::default()
            });
            table
                .reconcile_nodes(tree, &window, |tree, change| {
                    if let TableNodeChange::Row(PoolChange::Bind { node, .. })
                    | TableNodeChange::Cell(PoolChange::Bind { node, .. }) = change
                    {
                        tree.set_pseudo_state(node, PseudoState::DISABLED, false);
                    }
                })
                .unwrap();
            layout_and_settle(tree, table);
            window
        };
        let target = |table: &MountedTable, key| {
            if select_cells {
                table.cell_node(&cell(key, "value"))
            } else {
                table.row_node(&row(key))
            }
        };
        let skipped_head = if select_cells { "d" } else { "c" };
        for (disabled, head) in [(true, skipped_head), (false, "b")] {
            show(&mut ui.tree, table, 20.0, 40.0);
            ui.tree.set_pseudo_state(
                table.row_node(&row("b")).unwrap(),
                PseudoState::DISABLED,
                disabled,
            );
            ui.tree.set_pseudo_state(
                table.cell_node(&cell("c", "value")).unwrap(),
                PseudoState::DISABLED,
                disabled,
            );
            for key in [KeyCode::PageDown, KeyCode::Arrow(NavDirection::Down)] {
                let window = show(&mut ui.tree, table, 0.0, 20.0);
                assert!(table.row_node(&row("b")).is_none());
                assert!(table.cell_node(&cell("c", "value")).is_none());
                table.table.clear_selection();
                assert!(ui.tree.set_focus_in(surface, target(table, "a").unwrap()));
                assert!(table.handle_row_key(
                    &mut ui.tree,
                    &window,
                    &InputEvent::KeyDown {
                        stroke: KeyStroke::logical(
                            key,
                            Modifiers {
                                shift: true,
                                ..Default::default()
                            },
                        ),
                        repeat: false,
                    },
                ));

                let mut selected: Vec<_> = if select_cells {
                    table.table.selected_cells().map(|(row, _)| row).collect()
                } else {
                    table
                        .table
                        .row_selection()
                        .iter()
                        .map(|row| row.as_str())
                        .collect()
                };
                selected.sort_unstable();
                assert_eq!(selected, ["a", head]);
                let [_, offset] = table.take_scroll_offsets_in(&ui.tree).unwrap();
                show(&mut ui.tree, table, offset, 20.0);
                assert_eq!(ui.tree.focused(), Some(target(table, head).unwrap()));
            }
        }
    }
}

#[test]
fn passive_cell_recycling_rebinds_active_descendant_and_recovers_both_axes() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["a", "b"].map(Row::new).into())
        .unwrap();
    table
        .table
        .set_columns(
            ["first", "second", "third"]
                .map(|key| ColumnDef::new(key, 40.0))
                .into(),
        )
        .unwrap();
    let request = WindowRequest {
        viewport: [40.0, 10.5],
        ..Default::default()
    };
    let show = |tree: &mut UiTree, table: &mut MountedTable, scroll| {
        let window = table.table.window(WindowRequest { scroll, ..request });
        table.reconcile_nodes(tree, &window, |_, _| {}).unwrap();
        layout_and_settle(tree, table);
        window
    };
    show(&mut ui.tree, table, [0.0, 0.0]);
    let first = cell("a", "first");
    let node = table.cell_node(&first).unwrap();
    assert!(ui.tree.set_focus_in(surface, node));
    show(&mut ui.tree, table, [80.0, 0.0]);
    assert!(table.cell_node(&first).is_none());
    assert_eq!(ui.tree.focused(), Some(ui.id));
    assert_eq!(
        ui.tree.semantic_node(ui.id).unwrap().active_descendant,
        None
    );
    assert_eq!(table.take_scroll_offsets_in(&ui.tree), None);

    show(&mut ui.tree, table, [0.0, 0.0]);
    let first_node = table.cell_node(&first);
    assert_eq!(ui.tree.focused(), first_node);
    assert_eq!(
        ui.tree.semantic_node(ui.id).unwrap().active_descendant,
        first_node
    );

    let away = show(&mut ui.tree, table, [80.0, 10.5]);
    let right = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Modifiers::default()),
        repeat: false,
    };
    assert!(table.handle_row_key(&mut ui.tree, &away, &right));
    let scroll = table.take_scroll_offsets_in(&ui.tree).unwrap();
    assert_eq!(scroll, [40.0, 0.0]);
    show(&mut ui.tree, table, scroll);
    let second = table.cell_node(&cell("a", "second"));
    assert_eq!(ui.tree.focused(), second);
    assert_eq!(
        ui.tree.semantic_node(ui.id).unwrap().active_descendant,
        second
    );
}

#[test]
fn fixed_header_selection_and_pool_traversal_follow_the_current_table_order() {
    let mut ui = Fixture::from_source(
        r#"@fret(1)

        component Viewport() wraps headless::DataTable {
            scroll_view(axis: .y, role: .box)
        }
        export component Main() {
            col(role: .table) {
                Viewport()
                row(role: .row) {
                    text("Name", role: .columnheader)
                    text("Rank", role: .columnheader)
                }
            }
        }
    "#,
    );
    let viewport = ui.divider;
    let header = ui.tree.children(ui.id)[1];
    let table = ui.tables.get_mut(viewport).unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("rank", 40.0),
        ])
        .unwrap();
    let ranked = |key, rank| {
        let mut record = Row::new(key);
        record.cells.insert("rank".into(), UiValue::I64(rank));
        record
    };
    table
        .table
        .set_rows(vec![ranked("one", 1), ranked("two", 2)])
        .unwrap();
    assert!(table.table.select_cell("two", "rank", false, false));
    let request = WindowRequest {
        viewport: [80.0, 48.0],
        ..Default::default()
    };
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    assert_eq!(ui.tree.children(ui.id), [header, viewport]);
    let position = |tree: &UiTree, node| tree.semantic_node(node).unwrap().position_in_set;
    assert_eq!(ui.tree.semantic_node(ui.id).unwrap().size_of_set, Some(3));
    assert_eq!(window.column_count(), 2);
    assert_eq!(position(&ui.tree, header), Some(1));
    assert_eq!(position(&ui.tree, ui.tree.children(header)[1]), Some(2));
    let first = table.row_node(&row("one")).unwrap();
    let second = table.row_node(&row("two")).unwrap();
    let selected = table.cell_node(&cell("two", "rank")).unwrap();
    let name = table.cell_node(&cell("two", "name")).unwrap();
    assert_eq!(position(&ui.tree, first), Some(2));
    assert!(
        ui.tree
            .semantic_node(selected)
            .unwrap()
            .flags
            .contains(SemanticsFlags::SELECTED)
    );

    table.table.set_sort(vec![SortColumn {
        column: "rank".into(),
        direction: SortDirection::Descending,
    }]);
    assert!(table.table.move_column("rank", 0));
    let sorted = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &sorted, |_, _| {})
        .unwrap();
    assert_eq!(
        ui.tree.children(ui.tree.parent(first).unwrap()),
        [second, first]
    );
    assert_eq!(
        ui.tree.children(ui.tree.parent(selected).unwrap()),
        [selected, name]
    );
    assert_eq!(position(&ui.tree, second), Some(2));
    assert_eq!(position(&ui.tree, selected), Some(1));
}

#[test]
fn paging_select_all_typeahead_and_reorder_share_the_projected_rows() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Single);
    table
        .table
        .set_rows(["alpha", "bravo", "charlie", "delta"].map(Row::new).into())
        .unwrap();
    let request = WindowRequest {
        viewport: [120.0, 21.0],
        ..Default::default()
    };
    let first = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &first, |_, _| {})
        .unwrap();
    ui.tree.set_focus(table.row_node(&row("alpha")));
    let key = |key, modifiers| InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    };
    assert!(table.handle_row_key(
        &mut ui.tree,
        &first,
        &key(KeyCode::PageDown, Modifiers::default())
    ));
    let offset = table.take_scroll_request().unwrap();
    let page = table.table.window(WindowRequest {
        scroll: [0.0, offset],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &page, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(ui.tree.focused(), table.row_node(&row("charlie")));
    let primary = ui.tree.shortcut_platform().primary_modifiers();
    assert!(table.handle_row_key(
        &mut ui.tree,
        &page,
        &key(KeyCode::Character("a".into()), primary)
    ));
    assert_eq!(table.table.row_selection().len(), 4);
    assert!(table.handle_row_key(&mut ui.tree, &page, &InputEvent::TextCommit("de".into())));
    let offset = table.take_scroll_request().unwrap();
    let end = table.table.window(WindowRequest {
        scroll: [0.0, offset],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &end, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    let delta = table.row_node(&row("delta")).unwrap();
    assert_eq!(ui.tree.focused(), Some(delta));
    assert!(table.handle_row_key(
        &mut ui.tree,
        &end,
        &key(KeyCode::GamepadL1, Modifiers::default())
    ));
    assert_eq!(table.table.row_order()[2].key, row("delta"));
    let offset = table.take_scroll_request().unwrap();
    let reordered = table.table.window(WindowRequest {
        scroll: [0.0, offset],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &reordered, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    assert_eq!(ui.tree.focused(), table.row_node(&row("delta")));
    assert!(table.handle_row_key(
        &mut ui.tree,
        &reordered,
        &key(
            KeyCode::Arrow(NavDirection::Up),
            Modifiers {
                alt: true,
                ..Default::default()
            }
        )
    ));
    assert_eq!(table.table.row_order()[1].key, row("delta"));
    assert!(ui.tree.set_focus_in(surface, ui.id));
    assert!(!table.handle_row_key(
        &mut ui.tree,
        &reordered,
        &InputEvent::Navigate {
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId(1)
        }
    ));
}

#[test]
fn table_typeahead_restarts_when_the_seat_is_reused() {
    let mut ui = Fixture::new();
    let surface = ui.mounted.root();
    let seat = SeatId(2);
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["start", "amber", "abacus", "blue"].map(Row::new).into())
        .unwrap();
    let window = table.table.window(WindowRequest {
        viewport: [120.0, 120.0],
        ..Default::default()
    });
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    layout_and_settle(&mut ui.tree, table);
    for (text, expected) in [("a", "amber"), ("b", "blue")] {
        assert!(
            ui.tree
                .set_focus_for_seat(surface, seat, table.row_node(&row("start")).unwrap())
        );
        assert!(table.handle_row_key_for_seat(
            &mut ui.tree,
            &window,
            seat,
            &InputEvent::TextCommit(text.into())
        ));
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        layout_and_settle(&mut ui.tree, table);
        assert_eq!(
            ui.tree.focused_for_seat(seat),
            table.row_node(&row(expected))
        );
        ui.tree.retire_input_seat(seat);
    }
}

#[test]
fn reactive_configuration_and_hot_reload_keep_keyed_state_and_clean_retagged_nodes() {
    let mut ui = Fixture::new();
    let sem = ui.tree.semantic_node(ui.id).unwrap();
    assert_eq!((sem.role, sem.size_of_set), (SemanticsRole::Table, Some(0)));
    let table = ui.tables.get_mut(ui.id).unwrap();
    assert_eq!(table.table.row_height(), 10.5);
    table
        .table
        .set_rows(vec![Row::new("one"), Row::new("two")])
        .unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 40.0)])
        .unwrap();
    assert!(table.table.set_column_size("name", 45.25));
    assert!(table.table.select_row("one", false, false));
    assert!(table.table.select_cell("one", "name", false, false));
    let request = WindowRequest {
        viewport: [80.0, 80.0],
        ..WindowRequest::default()
    };
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    let row = table.row_node(&row("one")).unwrap();
    let cell = table.cell_node(&cell("one", "name")).unwrap();
    assert_eq!(through_clip(&ui.tree, row), Some(ui.id));
    assert_eq!(through_clip(&ui.tree, cell), Some(row));
    assert_eq!(ui.tree.semantic_node(ui.id).unwrap().size_of_set, Some(2));

    let height = ui.store.path("row_height");
    let _ = ui
        .store
        .set(height, fret_core::layout::Length::Px(18.75).into());
    ui.mounted.flush(&mut ui.tree, &mut ui.store).unwrap();
    ui.deliver_delta();
    assert_eq!(ui.tables.get(ui.id).unwrap().table.row_height(), 18.75);
    let _ = ui
        .store
        .set(height, fret_core::layout::Length::Px(-1.0).into());
    ui.mounted.flush(&mut ui.tree, &mut ui.store).unwrap();
    ui.deliver_delta();
    assert_eq!(
        ui.tables.get(ui.id).unwrap().table.row_height(),
        DEFAULT_ROW_HEIGHT
    );

    ui.reload(&SOURCE.replace("row_height: row_height", "row_height: 31.5px"));
    let table = ui.tables.get_mut(ui.id).unwrap();
    assert_eq!(table.table.row_height(), 31.5);
    assert_eq!(table.table.column("name").unwrap().size, 45.25);
    assert!(table.table.row_selection().contains("one"));
    assert!(table.table.cell_selected("one", "name"));
    assert_eq!(table.table.window(request).content_size[1], 63.0);
    assert_eq!(
        table.cell_node(&CellKey {
            row: "one".into(),
            column: "name".into()
        }),
        Some(cell)
    );
    assert_eq!(through_clip(&ui.tree, cell), Some(row));

    let bad_source = SOURCE.replace("row_height: row_height", "row_height: missing_height");
    let err = parse_blueprint(&bad_source).unwrap_err();
    assert!(err.message.contains("missing_height"));
    assert_eq!(ui.mounted.tag(ui.id), Some("data_table"));
    ui.reload(&SOURCE.replace("row_height: row_height, ", ""));
    assert_eq!(
        ui.tables.get(ui.id).unwrap().table.row_height(),
        DEFAULT_ROW_HEIGHT
    );

    let slot_width = ui.store.path("slot_width");
    let _ = ui.store.set(slot_width, UiValue::I64(40));
    let binding = Arc::new(CompiledExpr::Direct(slot_width));
    for node in [row, cell] {
        ui.store.replace_bindings(
            &ui.tree,
            node,
            [("width".into(), Arc::clone(&binding), None)],
        );
    }
    assert_eq!(ui.store.flush(&mut ui.tree).bindings_evaluated, 2);

    ui.reload(
        &SOURCE
            .replace(" wraps headless::DataTable", "")
            .replace("row_height: row_height, ", ""),
    );
    let retired_table = ui.id;
    let replacement = ui.tree.children(ui.mounted.root())[0];
    assert_ne!(replacement, retired_table);
    assert_ne!(ui.mounted.tag(replacement), Some(DATA_TABLE_TAG.tag));
    assert!(ui.tables.get(retired_table).is_none());
    assert!(ui.tree.kind(row).is_none() && ui.tree.kind(cell).is_none());
    assert_eq!(ui.tree.children(replacement).len(), 1);
    let sem = ui.tree.semantic_node(replacement).unwrap();
    assert_eq!(
        (sem.role, sem.size_of_set),
        (SemanticsRole::ScrollView, None)
    );
    let _ = ui.store.set(slot_width, UiValue::I64(50));
    assert_eq!(ui.store.flush(&mut ui.tree).bindings_evaluated, 0);

    ui.reload(SOURCE);
    ui.id = ui.tree.children(ui.mounted.root())[0];
    let table = ui.tables.get_mut(ui.id).unwrap();
    table.table.set_rows(vec![Row::new("last")]).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 40.0)])
        .unwrap();
    let window = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    let last_row = table.row_node(&self::row("last")).unwrap();
    let last_cell = table.cell_node(&self::cell("last", "name")).unwrap();
    let cell_identity = ui.tree.semantics_id(last_cell);
    ui.tree.detach_subtree(last_cell).unwrap();

    let final_delta = ui.mounted.unmount(&mut ui.tree, &mut ui.store);
    assert!(final_delta.removed.contains(&ui.id));
    assert!(ui.tables.get(ui.id).is_some());
    assert!(ui.tree.kind(last_row).is_none());
    assert!(ui.tree.kind(last_cell).is_some());
    let mut retired = Vec::new();
    for _ in 0..2 {
        ui.tables
            .apply_delta(&mut ui.tree, &ui.store, None, &final_delta, |tree, node| {
                retired.push((node, tree.kind(node).is_some()));
            });
    }
    assert_eq!(retired, [(last_cell, true), (last_row, false)]);
    assert!(ui.tables.get(ui.id).is_none());
    assert!(ui.tree.node_for_semantics_id(cell_identity).is_none());
    assert!(ui.tree.is_empty());
}

#[test]
fn virtual_nodes_preserve_surviving_keys_and_rebind_reused_cells() {
    let mut ui = Fixture::new();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(vec![Row::new("one"), Row::new("two"), Row::new("three")])
        .unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("value", 40.0),
        ])
        .unwrap();
    let request = WindowRequest {
        viewport: [40.0, 21.0],
        ..WindowRequest::default()
    };
    let first = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &first, |_, _| {})
        .unwrap();
    assert_eq!(ui.tree.semantic_node(ui.id).unwrap().size_of_set, Some(3));
    let stable_row = table.row_node(&row("two")).unwrap();
    let stable_cell = table.cell_node(&cell("two", "name")).unwrap();
    let reused_cell = table.cell_node(&cell("one", "name")).unwrap();
    let position = |tree: &UiTree, node, role| {
        let sem = tree.semantic_node(node).unwrap();
        assert_eq!(sem.role, role);
        (sem.position_in_set, sem.size_of_set)
    };
    assert_eq!(
        position(&ui.tree, stable_row, SemanticsRole::Row),
        (Some(2), Some(2))
    );
    assert_eq!(
        position(&ui.tree, stable_cell, SemanticsRole::Cell),
        (Some(1), None)
    );
    let live_count = ui.tree.len();
    let second = table.table.window(WindowRequest {
        scroll: [0.0, 10.5],
        ..request
    });
    let mut rebinds = 0;
    table
        .reconcile_nodes(&mut ui.tree, &second, |_, event| {
            if let TableNodeChange::Cell(PoolChange::Bind {
                key,
                node,
                previous,
            }) = event
            {
                assert_eq!(previous, Some(&cell("one", "name")));
                assert_eq!(key, &cell("three", "name"));
                assert_eq!(node, reused_cell);
                rebinds += 1;
            }
        })
        .unwrap();
    assert_eq!(rebinds, 1);
    assert_eq!(ui.tree.len(), live_count);
    assert_eq!(table.row_node(&row("two")), Some(stable_row));
    assert_eq!(table.cell_node(&cell("two", "name")), Some(stable_cell));
    let third = table.row_node(&row("three")).unwrap();
    assert_eq!(
        position(&ui.tree, third, SemanticsRole::Row),
        (Some(3), Some(2))
    );

    let moved = table.table.window(WindowRequest {
        scroll: [40.0, 10.5],
        ..request
    });
    table
        .reconcile_nodes(&mut ui.tree, &moved, |_, _| {})
        .unwrap();
    assert_eq!(ui.tree.len(), live_count);
    assert!(table.cell_node(&cell("two", "name")).is_none());
    let current = table.cell_node(&cell("two", "value")).unwrap();
    let identity = ui.tree.semantics_id(current);
    assert_eq!(through_clip(&ui.tree, current), Some(stable_row));
    assert_eq!(
        position(&ui.tree, current, SemanticsRole::Cell),
        (Some(2), None)
    );

    table
        .table
        .set_rows(["new", "one", "two", "three"].map(Row::new).into())
        .unwrap();
    assert!(table.table.set_column_visible("name", false));
    let changed = table.table.window(WindowRequest {
        scroll: [0.0, 21.0],
        ..request
    });
    let mut refreshed = 0;
    table
        .reconcile_nodes(&mut ui.tree, &changed, |_, event| match event {
            TableNodeChange::Row(PoolChange::Bind { key, previous, .. }) => {
                assert_eq!(previous, Some(key))
            }
            TableNodeChange::Cell(PoolChange::Bind { key, previous, .. }) => {
                assert_eq!(previous, Some(key));
                refreshed += 1;
            }
            _ => panic!("the window's keys survived"),
        })
        .unwrap();
    assert_eq!(refreshed, 2);
    assert_eq!(table.row_node(&row("two")), Some(stable_row));
    assert_eq!(table.cell_node(&cell("two", "value")), Some(current));
    assert_eq!(ui.tree.semantics_id(current), identity);
    assert_eq!(ui.tree.semantic_node(ui.id).unwrap().size_of_set, Some(4));
    assert_eq!(
        position(&ui.tree, stable_row, SemanticsRole::Row),
        (Some(3), Some(1))
    );
    assert_eq!(
        position(&ui.tree, current, SemanticsRole::Cell),
        (Some(1), None)
    );
}

#[test]
fn virtual_cells_survive_reshapes_and_are_removed_before_their_rows() {
    let mut ui = Fixture::new();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(["one", "two", "three"].map(Row::new).into())
        .unwrap();
    table
        .table
        .set_columns(
            ["name", "value", "unit"]
                .map(|key| ColumnDef::new(key, 40.0))
                .into(),
        )
        .unwrap();
    let window = |viewport| WindowRequest {
        viewport,
        ..Default::default()
    };
    let before = table.table.window(window([40.0, 31.5]));
    let mut old = Vec::new();
    table
        .reconcile_nodes(&mut ui.tree, &before, |tree, change| {
            if let TableNodeChange::Cell(PoolChange::Bind { node, .. }) = change {
                let child = tree.spawn(NodeKind::Box, Default::default());
                tree.append_child(node, child).unwrap();
                old.push((node, child));
            }
        })
        .unwrap();
    assert_eq!(old.len(), 3);
    let remaining_row = table.row_node(&row("one")).unwrap();
    let after = table.table.window(window([120.0, 10.5]));
    let mut rebound = 0;
    table
        .reconcile_nodes(&mut ui.tree, &after, |tree, change| match change {
            TableNodeChange::Cell(PoolChange::Bind {
                node,
                previous: Some(_),
                ..
            }) => {
                assert!(
                    old.iter()
                        .any(|&(cell, child)| cell == node && tree.parent(child) == Some(node))
                );
                assert_eq!(through_clip(tree, node), Some(remaining_row));
                rebound += 1;
            }
            TableNodeChange::Cell(
                PoolChange::Bind { previous: None, .. } | PoolChange::Remove { .. },
            ) => {
                panic!("a 3×1 to 1×3 window should reuse all cells");
            }
            _ => {}
        })
        .unwrap();
    assert_eq!(rebound, 2);
    for column in ["name", "value", "unit"] {
        let node = table.cell_node(&cell("one", column)).unwrap();
        assert_eq!(through_clip(&ui.tree, node), Some(remaining_row));
    }
    let empty = table.table.window(window([0.0, 0.0]));
    let mut removed = 0;
    table
        .reconcile_nodes(&mut ui.tree, &empty, |tree, change| match change {
            TableNodeChange::Cell(PoolChange::Remove { node, .. }) => {
                assert!(
                    old.iter()
                        .any(|&(cell, child)| cell == node && tree.parent(child) == Some(node))
                );
                removed += 1;
            }
            TableNodeChange::Row(PoolChange::Remove { .. }) => assert_eq!(removed, 3),
            _ => {}
        })
        .unwrap();
    assert_eq!(removed, 3);
    assert!(
        old.iter()
            .all(|&(node, child)| ui.tree.kind(node).is_none() && ui.tree.kind(child).is_none())
    );
}

#[test]
fn recycling_a_data_row_for_a_group_does_not_delete_a_recycled_cell() {
    let mut ui = Fixture::new();
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_columns([ColumnDef::new("name", 40.0)].into())
        .unwrap();
    let request = WindowRequest {
        viewport: [40.0, 21.0],
        ..Default::default()
    };
    table.table.set_rows([Row::new("one")].into()).unwrap();
    let before = table.table.window(request);
    table
        .reconcile_nodes(&mut ui.tree, &before, |_, _| {})
        .unwrap();
    let old_row = table.row_node(&row("one")).unwrap();
    let old_cell = table.cell_node(&cell("one", "name")).unwrap();
    let child = ui.tree.spawn(NodeKind::Box, Default::default());
    ui.tree.append_child(old_cell, child).unwrap();
    ui.tree
        .node_mut(old_cell)
        .and_then(|mut node| node.set_text("Old"))
        .unwrap();
    let style = ui
        .tree
        .style(old_cell)
        .unwrap()
        .with(|style| style.focus_mode = fret_core::FocusMode::All);
    ui.tree
        .node_mut(old_cell)
        .unwrap()
        .set_style(style)
        .unwrap();
    ui.tree.set_text_input(old_cell, Some(Default::default()));

    table.table.set_rows([Row::new("two")].into()).unwrap();
    table.table.set_group_by(Some("group".into()));
    let after = table.table.window(request);
    assert_eq!(after.rows.len(), 2);
    table
        .reconcile_nodes(&mut ui.tree, &after, |tree, change| match change {
            TableNodeChange::Row(PoolChange::Bind {
                key: TableRowKey::Group { .. },
                node,
                previous: Some(_),
            }) => {
                assert_eq!(node, old_row);
                while let Some(&child) = tree.children(node).first() {
                    let _ = tree.remove_subtree(child);
                }
                tree.set_focus(Some(old_cell));
                assert!(tree.is_text_editing(old_cell));
            }
            TableNodeChange::Cell(PoolChange::Bind {
                node,
                previous: Some(_),
                ..
            }) => {
                assert_eq!(node, old_cell);
                assert!(!tree.is_text_editing(node));
                assert!(tree.node_mut(node).is_ok_and(|mut node| {
                    node.apply_property("value", &UiValue::Str("New".into()))
                }));
            }
            _ => {}
        })
        .unwrap();
    assert_eq!(table.cell_node(&cell("two", "name")), Some(old_cell));
    assert_eq!(ui.tree.parent(child), Some(old_cell));
    assert_eq!(
        through_clip(&ui.tree, old_cell),
        table.row_node(&row("two"))
    );
    assert_eq!(ui.tree.kind(old_cell), Some(&NodeKind::Text("New".into())));
}

#[test]
fn active_edit_pins_exact_cell_across_both_axes_until_it_becomes_ineligible() {
    let mut ui = Fixture::new();
    let name = ui.store.path("name");
    let value = ui.store.path("value");
    let table = ui.tables.get_mut(ui.id).unwrap();
    table
        .table
        .set_rows(vec![Row::new("one"), Row::new("two")])
        .unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 40.0),
            ColumnDef::new("value", 40.0),
        ])
        .unwrap();
    let bind = |tree: &mut UiTree, event: TableNodeChange<'_>| {
        if let TableNodeChange::Cell(PoolChange::Bind {
            key,
            node,
            previous,
        }) = event
        {
            let (text, path) = if key.column.as_str() == "name" {
                ("First", name)
            } else {
                ("Second", value)
            };
            if previous.is_none() {
                tree.node_mut(node)
                    .and_then(|mut node| node.set_text(text))
                    .unwrap();
            } else {
                let _ = tree
                    .node_mut(node)
                    .is_ok_and(|mut node| node.apply_property("value", &UiValue::Str(text.into())));
            }
            let binding = WriteBinding {
                path,
                commit: CommitPolicy::Enter,
            };
            tree.set_write_bindings(node, &[("value".into(), binding)]);
            let style = tree
                .style(node)
                .unwrap()
                .with(|style| style.focus_mode = fret_core::FocusMode::All);
            tree.node_mut(node).unwrap().set_style(style).unwrap();
            tree.set_text_input(node, Some(Default::default()));
        }
    };
    let request = WindowRequest {
        viewport: [40.0, 10.5],
        ..WindowRequest::default()
    };
    let first = table.table.window(request);
    table.reconcile_nodes(&mut ui.tree, &first, bind).unwrap();
    let node = table.cell_node(&cell("one", "name")).unwrap();
    let row_node = table.row_node(&row("one")).unwrap();
    let identity = ui.tree.semantics_id(node);
    let root = ui.mounted.root();
    ui.tree.set_focus(Some(node));
    let _ = ui.tree.dispatch(
        root,
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    table.reconcile_nodes(&mut ui.tree, &first, bind).unwrap();
    assert_eq!(ui.tree.focused(), Some(node));
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "First draft");

    let second = table.table.window(WindowRequest {
        scroll: [40.0, 10.5],
        ..request
    });
    table.reconcile_nodes(&mut ui.tree, &second, bind).unwrap();
    assert_eq!(table.row_node(&row("one")), Some(row_node));
    assert_eq!(table.cell_node(&cell("one", "name")), Some(node));
    assert_eq!(ui.tree.semantics_id(node), identity);
    assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "First draft");
    assert!(table.cell_node(&cell("one", "value")).is_none());
    assert!(table.cell_node(&cell("two", "name")).is_none());
    assert!(table.cell_node(&cell("two", "value")).is_some());
    assert!(table.table.set_column_visible("name", false));
    let hidden = table.table.window(WindowRequest {
        scroll: second.scroll,
        ..request
    });
    table.reconcile_nodes(&mut ui.tree, &hidden, bind).unwrap();
    assert!(table.cell_node(&cell("one", "name")).is_none());
    assert_ne!(ui.tree.focused(), Some(node));
    assert!(!ui.tree.is_text_editing(node));
    let _ = ui.tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Enter,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
        Default::default(),
    );
    assert!(ui.tree.drain_actions().next().is_none());
}

#[test]
fn divider_captures_outside_the_hit_area_clamps_and_cancels() {
    let mut ui = Fixture::new();
    let mut column = ColumnDef::new("name", 40.0);
    column.min_size = 20.0;
    column.max_size = 80.0;
    ui.tables
        .get_mut(ui.id)
        .unwrap()
        .table
        .set_columns(vec![column])
        .unwrap();
    ui.tree.layout(
        LayoutPass::new(ViewportMetrics::new([120.0, 120.0])).with_measure(&mut |_, _, _, _, _| {
            Size {
                width: 0.0,
                height: 0.0,
            }
        }),
    );
    let bounds = ui.tree.visual_bounds(ui.divider).unwrap();
    let [x, y] = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let mouse = PointerId::Mouse;
    let down = || PointerPhase::Down(PointerButton::Primary).at(mouse, [x, y]);
    let movement = |x| PointerPhase::Move([0.0; 2]).at(mouse, [x, y]);
    let width = |ui: &Fixture| {
        ui.tables
            .get(ui.id)
            .unwrap()
            .table
            .column("name")
            .unwrap()
            .size
    };

    assert!(ui.resize_input(down(), true).consumed);
    let capture = ui.tree.pointer_capture(mouse).unwrap();
    assert_eq!(capture.target, ui.divider);
    assert!(capture.cancel_on_escape);
    let other = PointerPhase::Move([200.0, 0.0]).at(PointerId::Touch(1), [x + 200.0, y]);
    ui.resize_input(other, false);
    assert_eq!(width(&ui), 40.0);
    let outside = ui.resize_input(movement(x + 200.0), false);
    assert!(outside.consumed);
    assert_eq!(outside.target, Some(ui.divider));
    assert_eq!(width(&ui), 80.0);
    ui.resize_input(movement(x - 200.0), false);
    assert_eq!(width(&ui), 20.0);
    let release = PointerPhase::Up(PointerButton::Primary).at(mouse, [x + 25.5, y]);
    assert!(ui.resize_input(release, false).consumed);
    assert_eq!(width(&ui), 65.5);
    assert!(ui.tree.pointer_capture(mouse).is_none());

    ui.tables
        .get_mut(ui.id)
        .unwrap()
        .table
        .set_column_pin("name", ColumnPin::Right);
    assert!(ui.resize_input(down(), true).consumed);
    ui.resize_input(movement(x - 100.0), false);
    assert_eq!(width(&ui), 80.0);
    let escape = InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Escape,
            modifiers: Modifiers::default(),
        },
        repeat: false,
    };
    let mut response = ui
        .tree
        .dispatch(ui.mounted.root(), escape.clone(), Default::default());
    assert!(ui.tables.get_mut(ui.id).unwrap().handle_resize_input(
        &mut ui.tree,
        None,
        &escape,
        &mut response,
    ));
    assert_eq!(width(&ui), 65.5);
    assert!(ui.tree.pointer_capture(mouse).is_none());

    ui.resize_input(down(), true);
    ui.resize_input(movement(x - 100.0), false);
    assert_eq!(width(&ui), 80.0);
    let set_visible = |ui: &mut Fixture, visible| {
        ui.tables
            .get_mut(ui.id)
            .unwrap()
            .table
            .set_column_visible("name", visible)
    };
    assert!(set_visible(&mut ui, false));
    let other = InputEvent::Confirm {
        seat: SeatId(3),
        device: ActiveInputDevice::Gamepad,
    };
    let mut response = ui
        .tree
        .dispatch(ui.mounted.root(), other.clone(), Default::default());
    assert!(!response.consumed);
    assert!(ui.tables.get_mut(ui.id).unwrap().handle_resize_input(
        &mut ui.tree,
        None,
        &other,
        &mut response,
    ));
    assert!(!response.consumed);
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert!(set_visible(&mut ui, true));
    assert_eq!(width(&ui), 65.5);

    ui.tree
        .set_drag_source(ui.id, Some(DragPayload::new(DragKindId(1), 1)));
    ui.resize_input(down(), true);
    ui.resize_input(movement(x - 100.0), false);
    assert!(ui.tree.drag_session().is_none());
    assert!(ui.tree.pointer_capture(mouse).is_some());
    assert_eq!(width(&ui), 80.0);
    ui.reload(
        &SOURCE
            .replace(" wraps headless::DataTable", "")
            .replace("row_height: row_height, ", ""),
    );
    assert!(ui.tables.get(ui.id).is_none());
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert!(ui.tree.kind(ui.divider).is_some());
}

#[test]
fn resizing_uses_layout_pixels_under_a_transformed_table() {
    use fret_core::Transform2d;

    let mut ui = Fixture::new();
    ui.tables
        .get_mut(ui.id)
        .unwrap()
        .table
        .set_columns(vec![ColumnDef::new("name", 40.0)])
        .unwrap();
    ui.tree
        .node_mut(ui.id)
        .unwrap()
        .set_transform(Transform2d {
            scale: [2.0, 2.0],
            ..Default::default()
        })
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([300.0, 300.0])));
    let bounds = ui.tree.visual_bounds(ui.divider).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
    assert!(ui.resize_input(down, true).consumed);
    let release =
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [point[0] + 20.0, point[1]]);
    assert!(ui.resize_input(release, false).consumed);
    let size = ui
        .tables
        .get(ui.id)
        .unwrap()
        .table
        .column("name")
        .unwrap()
        .size;
    assert!((size - 50.0).abs() < 1e-4);
}
