#[path = "../../../fret-ui-assets/tests/fixtures/packages.rs"]
mod packages;

use std::time::Duration;

use fret_base::RowKey;
use fret_core::{
    CursorIcon, InputDeviceId, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerDispatchOptions, PointerId, PseudoState, UiValue,
    input::PointerPhase,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole, SortDirection},
};
use fret_data::{DataStore, patch::MountOptions};
use fret_table::{
    CellKey, ColumnDef, ColumnPin, DATA_TABLE_TAG, Row, SelectionMode, Tables, WindowRequest,
};
use fret_test::{FretTester, matrix::MemoryFixtureAssets};
use packages::{APP_MANIFEST, packages};

fn mount(theme: &str, body: &str) -> (FretTester, Tables) {
    let source = format!(
        r#"@fret(1)
import {{ {theme} }} from "@fret_ui/app"
import {{ DataTable }} from "@fret_ui/app/components/data_table.fret"
export component Main() {{
    col(w: 100%, h: 100%) @theme(apply: {theme}) {{
        {body}
    }}
}}
"#
    );
    let blueprint =
        MemoryFixtureAssets::new(&[("fret.toml", APP_MANIFEST), ("src/main.fret", &source)])
            .with_packages(packages())
            .load("src/main.fret")
            .unwrap();
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Main",
        (200.0, 160.0),
        &[DATA_TABLE_TAG],
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    (ui, tables)
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).unwrap()
}

fn column_key(id: u64) -> fret_table::ColumnKey {
    RowKey::Uint(id).focus_key()
}

fn heading(ui: &FretTester, id: u64) -> NodeId {
    let mount = ui.mounted().unwrap();
    mount
        .live_nodes()
        .find(|&node| {
            ui.tree
                .authored_semantics(node)
                .is_some_and(|sem| sem.role == SemanticsRole::ColumnHeader)
                && mount.active_prop(&ui.store, node, "item_key") == Some(UiValue::U64(id))
        })
        .unwrap()
}

#[test]
fn table_reorder_and_marquee_keep_the_starting_physical_pointer() {
    let (mut ui, mut tables) = mount(
        "light",
        r#"
        DataTable(w: 180px, columns: [{ id: 1, label: "Name" }, { id: 2, label: "Qty" }])
        "#,
    );
    let node = keyed(&ui, "data_table_viewport");
    let [name_key, qty_key] = [1, 2].map(column_key);
    let [name, qty] = [1, 2].map(|id| heading(&ui, id));
    let table = tables.get_mut(node).unwrap();
    table
        .table
        .set_columns(
            [
                ColumnDef::new(name_key.clone(), 64.0),
                ColumnDef::new(qty_key.clone(), 64.0),
            ]
            .into(),
        )
        .unwrap();
    table
        .table
        .set_rows([Row::new("a"), Row::new("b")].into())
        .unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Multiple);
    let bounds = ui.tree.bounds(node).unwrap();
    let request = WindowRequest {
        viewport: [f64::from(bounds.width), f64::from(bounds.height)],
        ..Default::default()
    };
    let reconcile = |ui: &mut FretTester, table: &mut fret_table::MountedTable| {
        let window = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        ui.layout();
    };
    reconcile(&mut ui, table);
    let center = |ui: &FretTester, node| {
        let bounds = ui.tree.bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    };
    let a = InputDeviceId(11);
    let b = InputDeviceId::DEFAULT;
    let id = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let motion = PointerPhase::Move([30.0, 0.0]);
    let surface = ui.root();
    let send =
        |ui: &mut FretTester, table: &mut fret_table::MountedTable, device, event: InputEvent| {
            let mut response = ui.tree.dispatch_with_pointer_options(
                surface,
                event.clone(),
                Default::default(),
                PointerDispatchOptions {
                    device: Some(device),
                    ..Default::default()
                },
            );
            table.handle_input(&mut ui.tree, &event, &mut response)
        };
    let [start, mut end] = [name, qty].map(|node| center(&ui, node));
    end[0] += 10.0;
    assert_eq!(ui.tree.hit_test(surface, start), Some(name));
    assert!(!send(&mut ui, table, a, down.at(id, start)));
    assert!(!send(&mut ui, table, b, motion.at(id, end)));
    assert!(table.column_drop_slot().is_none());
    assert!(send(&mut ui, table, a, motion.at(id, end)));
    let slot = table.column_drop_slot().unwrap().clone();
    for event in [
        motion.at(id, start),
        up.at(id, start),
        InputEvent::PointerCancel { id },
    ] {
        assert!(!send(&mut ui, table, b, event));
        assert_eq!(table.column_drop_slot(), Some(&slot));
        assert!(table.take_column_order_change().is_none());
    }
    assert!(send(&mut ui, table, a, up.at(id, end)));
    assert!(table.take_column_order_change().is_some());
    assert!(table.column_drop_slot().is_none());
    assert!(ui.tree.pointer_capture_for_device(a, id).is_none());

    reconcile(&mut ui, table);
    let cell = |ui: &FretTester, row: &str, column: &str| {
        center(
            ui,
            table
                .cell_node(&CellKey {
                    row: row.into(),
                    column: column.into(),
                })
                .unwrap(),
        )
    };
    let (start, end) = (cell(&ui, "a", &qty_key), cell(&ui, "b", &name_key));
    assert!(!send(&mut ui, table, a, down.at(id, start)));
    assert!(send(&mut ui, table, a, motion.at(id, end)));
    let marquee = table.marquee().unwrap();
    for event in [
        motion.at(id, start),
        up.at(id, start),
        InputEvent::PointerCancel { id },
    ] {
        assert!(!send(&mut ui, table, b, event));
        assert_eq!(table.marquee(), Some(marquee));
        assert_eq!(table.table.selected_cells().count(), 4);
    }
    assert!(send(&mut ui, table, a, up.at(id, end)));
    assert!(table.marquee().is_none());
    assert_eq!(table.table.selected_cells().count(), 4);
    assert!(ui.tree.pointer_capture_for_device(a, id).is_none());
}

#[test]
fn default_header_aligns_clips_sorts_and_resizes_through_dispatch() {
    let (mut ui, mut tables) = mount(
        "light",
        r#"
        DataTable(w: 142px, columns: [
            { id: 2, label: "Price" }, { id: 1, label: "Name" },
            { id: 3, label: "Qty" }, { id: 4, label: "Total" },
        ])
    "#,
    );
    let viewport = keyed(&ui, "data_table_viewport");
    let [name_key, price_key, qty_key, total_key] = [1, 2, 3, 4].map(column_key);
    let [name, price, qty, total] = [1, 2, 3, 4].map(|id| heading(&ui, id));
    let divider = |ui: &FretTester, heading| {
        ui.tree
            .children(ui.tree.parent(heading).unwrap())
            .iter()
            .copied()
            .find(|&id| ui.tree.key(id) == Some("data_table_resize"))
            .unwrap()
    };
    let name_divider = divider(&ui, name);
    let table = tables.get_mut(viewport).unwrap();
    let mut left = ColumnDef::new(name_key.clone(), 34.0);
    left.pin = ColumnPin::Left;
    let mut right = ColumnDef::new(total_key.clone(), 34.0);
    right.pin = ColumnPin::Right;
    table
        .table
        .set_columns(vec![
            ColumnDef::new(price_key.clone(), 64.0),
            left,
            ColumnDef::new(qty_key.clone(), 80.0),
            right,
        ])
        .unwrap();
    table
        .table
        .set_rows(
            [("high", 10), ("low", 1)]
                .map(|(key, value)| {
                    let mut row = Row::new(key);
                    row.cells.insert(price_key.clone(), UiValue::I64(value));
                    row
                })
                .into(),
        )
        .unwrap();
    let bounds = ui.tree.bounds(viewport).unwrap();
    let request = WindowRequest {
        viewport: [f64::from(bounds.width), f64::from(bounds.height)],
        scroll: [30.0, 0.0],
        overscan: [1, 0],
        ..Default::default()
    };
    let reconcile = |ui: &mut FretTester, table: &mut fret_table::MountedTable, request| {
        let window = table.table.window(request);
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        ui.layout();
        window
    };
    reconcile(&mut ui, table, request);
    assert!(ui.tree.eligibility(price).is_painted());
    for (key, heading) in [
        (&name_key, name),
        (&price_key, price),
        (&qty_key, qty),
        (&total_key, total),
    ] {
        let cell = table
            .cell_node(&CellKey {
                row: "high".into(),
                column: key.clone(),
            })
            .unwrap();
        let heading = ui.tree.bounds(heading).unwrap();
        let cell = ui.tree.bounds(cell).unwrap();
        assert_eq!((heading.x, heading.width), (cell.x, cell.width), "{key}");
    }
    let event_at = |phase: PointerPhase, point| phase.at(PointerId::Mouse, point);
    let dispatch = |ui: &mut FretTester, table: &mut fret_table::MountedTable, event| {
        let mut handled = false;
        ui.dispatch_with(event, |tree, event, response| {
            handled = table.handle_input(tree, event, response)
        });
        handled
    };
    let name_bounds = ui.tree.bounds(name).unwrap();
    let price_bounds = ui.tree.bounds(price).unwrap();
    let y = name_bounds.y + 10.0;
    let visible_price = [name_bounds.x + name_bounds.width + 4.0, y];
    let surface = ui.root();
    assert!(price_bounds.x < name_bounds.x + name_bounds.width);
    assert_eq!(
        ui.tree.hit_test(surface, [name_bounds.x + 8.0, y]),
        Some(name)
    );
    assert_eq!(ui.tree.hit_test(surface, visible_price), Some(price));
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    assert!(!dispatch(&mut ui, table, event_at(down, visible_price)));
    assert!(dispatch(&mut ui, table, event_at(up, visible_price)));
    let check_sort =
        |ui: &mut FretTester, table: &mut fret_table::MountedTable, direction, first: &str| {
            let window = reconcile(ui, table, request);
            let sem = ui.tree.semantic_node(price).unwrap();
            assert_eq!(sem.role, SemanticsRole::ColumnHeader);
            assert_eq!(sem.label.as_deref(), Some("Price"));
            assert_eq!(sem.properties.unwrap().sort_direction, Some(direction));
            assert_eq!(
                window.rows[0].row.key,
                fret_table::TableRowKey::Data(first.into())
            );
        };
    check_sort(&mut ui, table, SortDirection::Ascending, "low");
    for (key, direction, first) in [
        (KeyCode::Enter, SortDirection::Descending, "high"),
        (KeyCode::Space, SortDirection::Ascending, "low"),
    ] {
        assert!(ui.tree.set_focus_in(surface, price));
        assert!(dispatch(
            &mut ui,
            table,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, Default::default()),
                repeat: false
            }
        ));
        check_sort(&mut ui, table, direction, first);
    }
    let action = SemanticActionRequest {
        target: price,
        action: SemanticsActions::ACTIVATE,
        semantics_id: ui.tree.semantics_id(price),
        numeric: None,
    };
    assert!(table.handle_row_action(&ui.tree, surface, action));
    check_sort(&mut ui, table, SortDirection::Descending, "high");

    let bounds = ui.tree.bounds(name_divider).unwrap();
    let grip = [bounds.x + bounds.width * 0.5, y];
    assert_eq!(ui.tree.hit_test(surface, grip), Some(name_divider));
    assert_eq!(
        ui.tree.style(name_divider).unwrap().cursor,
        Some(CursorIcon::ColResize)
    );
    assert!(!dispatch(
        &mut ui,
        table,
        event_at(PointerPhase::Move([0.0; 2]), grip)
    ));
    assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::ColResize);
    assert!(dispatch(&mut ui, table, event_at(down, grip)));
    let end = [grip[0] + 10.0, y + 45.0];
    assert!(dispatch(
        &mut ui,
        table,
        event_at(PointerPhase::Move([10.0, 45.0]), end)
    ));
    assert!(dispatch(&mut ui, table, event_at(up, end)));
    check_sort(&mut ui, table, SortDirection::Descending, "high");
    assert_eq!(table.table.column(&name_key).unwrap().size, 44.0);
    assert_eq!(ui.tree.bounds(name).unwrap().width, 44.0);
    assert_eq!(
        ui.tree.bounds(total).unwrap().x,
        name_bounds.x + request.viewport[0] as f32 - 34.0
    );
    let end = reconcile(
        &mut ui,
        table,
        WindowRequest {
            scroll: [200.0, 0.0],
            ..request
        },
    );
    assert!(
        !end.columns
            .iter()
            .find(|col| col.key == price_key)
            .unwrap()
            .visible
    );
    assert!(ui.tree.bounds(price).is_none() || !ui.tree.is_available(price));
}

#[test]
fn row_and_cell_selection_remain_distinct_from_hover_and_focus_in_each_palette() {
    for theme in ["light", "dark", "high_contrast"] {
        let (mut ui, _) = mount(
            theme,
            r#"
            DataTable(rows: [{ id: 1, cells: [{ id: 2, label: "Cell" }] }])
        "#,
        );
        let mount = ui.mounted().unwrap();
        let [row, cell] = [SemanticsRole::Row, SemanticsRole::Cell].map(|role| {
            mount
                .live_nodes()
                .find(|&node| {
                    ui.tree
                        .authored_semantics(node)
                        .is_some_and(|sem| sem.role == role)
                        && mount.active_prop(&ui.store, node, "item_key").is_some()
                })
                .unwrap()
        });
        for node in [row, cell] {
            let mut state = |state| {
                ui.with_mount(|tree, store, _, mount| {
                    assert!(mount.force_pseudo(tree, store, node, Some(state)).unwrap());
                    let mut values = [None, None];
                    for (name, value, _, _) in mount.style_trace(tree, store, node).unwrap() {
                        match name {
                            "bg" => values[0] = value.cloned(),
                            "outline" => values[1] = value.cloned(),
                            _ => {}
                        }
                    }
                    values
                })
                .unwrap()
            };
            let [hover, _] = state(PseudoState::HOVERED);
            let [selected, outline] = state(PseudoState::SELECTED);
            let [selected_hover, hovered_outline] =
                state(PseudoState::SELECTED | PseudoState::HOVERED);
            let [selected_focus, focused_outline] =
                state(PseudoState::SELECTED | PseudoState::FOCUS_VISIBLE);
            assert!(matches!(selected, Some(UiValue::Color(_))));
            assert_ne!(selected, hover);
            assert_eq!(selected, selected_hover);
            assert_eq!(selected, selected_focus);
            assert_eq!(outline, hovered_outline);
            assert!(matches!(focused_outline, Some(UiValue::Object(_))));
            assert_ne!(outline, focused_outline);
        }
    }
}
