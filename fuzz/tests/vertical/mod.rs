mod dockspace_fuzz;
mod graph_fuzz;
mod grid_fuzz;
mod timeline_fuzz;

use std::time::Duration;

use fret_core::{ActiveInputDevice, InputEvent, NodeKind, RoutingVerdict, SeatId, UiTree};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_datetime::{
    CalendarLocaleLabels, CalendarOptions, CalendarState, Date, DateFormatSpec,
    mount::{DATETIME_TAGS, DateTimeMount, publish_calendar},
};
use fret_game::stack::{ActivatableStack, CancelOutcome, InputRoutePolicy};
use fret_table::{ColumnDef, DATA_TABLE_TAG, Row, TableRowKey, Tables, WindowRequest};
use fret_test::FretTester;

pub(super) fn replay(seed: &[u8; 2]) {
    match *seed {
        [0, mode] => activatable_stack(SeatId(u32::from(mode % 4))),
        [1, mode] => calendar(if mode == u8::MAX {
            usize::MAX
        } else {
            usize::from(mode)
        }),
        [2, mode] => table(if mode & 1 == 0 { 10_000 } else { 100_000 }),
        [3, mode] => grid_fuzz::fuzz_grid(&[mode, mode.wrapping_mul(3), mode.wrapping_add(7)]),
        [4, mode] => dockspace_fuzz::fuzz_dockspace(&[
            mode,
            mode.wrapping_mul(5),
            mode.wrapping_add(11),
            mode ^ 0x5a,
        ]),
        [5, mode] => graph_fuzz::fuzz_graph(&[
            mode,
            mode.wrapping_mul(7),
            mode.wrapping_add(13),
            mode ^ 0xa5,
        ]),
        [6, mode] => timeline_fuzz::fuzz_timeline(&[
            mode,
            mode.wrapping_mul(11),
            mode.wrapping_add(17),
            mode ^ 0x3c,
        ]),
        _ => panic!("unknown vertical corpus seed"),
    }
}

pub(super) fn replay_stream(kit: u8, stream: &[u8]) {
    match kit % 7 {
        0 => activatable_stack(SeatId(u32::from(stream.first().copied().unwrap_or(0) % 4))),
        1 => calendar(usize::from(stream.first().copied().unwrap_or(1) % 16)),
        2 => table(if stream.first().copied().unwrap_or(0) & 1 == 0 {
            1_000
        } else {
            10_000
        }),
        3 => grid_fuzz::fuzz_grid(stream),
        4 => dockspace_fuzz::fuzz_dockspace(stream),
        5 => graph_fuzz::fuzz_graph(stream),
        _ => timeline_fuzz::fuzz_timeline(stream),
    }
}

pub(super) fn present(ui: &mut FretTester) {
    ui.pump(Duration::from_millis(16)).unwrap();
    ui.assert_surface_invariants();
    ui.assert_layout_equivalent();
}

fn activatable_stack(seat: SeatId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let hud = tree
        .spawn_child(root, NodeKind::Box, Default::default())
        .unwrap();
    let screen = tree
        .spawn_child(hud, NodeKind::Box, Default::default())
        .unwrap();
    let studio = tree
        .spawn_child(root, NodeKind::Box, Default::default())
        .unwrap();
    let mut ui = FretTester::new(tree, DataStore::new(), root, (240.0, 90.0));
    let mut stack = ActivatableStack::new(&mut ui.tree, hud, InputRoutePolicy::GAME_ONLY).unwrap();
    let mut sibling =
        ActivatableStack::new(&mut ui.tree, studio, InputRoutePolicy::UI_ONLY).unwrap();
    stack
        .push_for_seat(&mut ui.tree, seat, screen, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    assert_eq!(stack.active_node_for_seat(seat), screen);
    assert!(ui.tree.set_seat_default_scope(seat, Some(studio)));
    stack.refresh(&mut ui.tree).unwrap();
    sibling.refresh(&mut ui.tree).unwrap();
    present(&mut ui);
    assert_eq!(ui.tree.seat_default_scope(seat), Some(studio));
    let verdict = ui.dispatch(InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    });
    assert!(verdict.consumed);
    assert_eq!(verdict.verdict, RoutingVerdict::ControlDefault);
    ui.dispatch(InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat,
    });
    assert_eq!(
        stack.handle_cancel(&mut ui.tree, seat).unwrap(),
        CancelOutcome::Popped(Some(screen))
    );
    present(&mut ui);
    assert_eq!(stack.active_node_for_seat(seat), hud);
    assert_eq!(ui.tree.seat_default_scope(seat), Some(studio));
}

fn calendar(months: usize) {
    let source = r#"@fret(1)
export component Main() {
    calendar(key: "calendar") {
        col(key: "grid") as export part grid
        frame(key: "next", w: 50px, h: 20px) as export part next_month
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (200.0, 80.0),
        DATETIME_TAGS,
    )
    .unwrap();
    let container = ui.tree.find_by_key(ui.root(), "calendar").unwrap();
    let grid = ui.tree.find_by_key(ui.root(), "grid").unwrap();
    let next = ui.tree.find_by_key(ui.root(), "next").unwrap();
    let mount = ui
        .with_mount(|tree, _, _, mounted| DateTimeMount::bind(tree, mounted, container))
        .unwrap()
        .unwrap();
    let mut calendar = CalendarState::new(
        Date::new(2024, 2, 29).unwrap(),
        CalendarOptions {
            number_of_months: months,
            ..Default::default()
        },
    );
    let labels = CalendarLocaleLabels::default();
    let path = ui.store.path("date.calendar");
    for (step, month) in ["2024-02-01", "2024-03-01"].into_iter().enumerate() {
        if step == 1 {
            let request = fret_core::semantics::SemanticActionRequest::new(
                &ui.tree,
                next,
                fret_core::semantics::SemanticsActions::ACTIVATE,
                None,
            );
            let target = ui
                .with_mount(|tree, store, _, mounted| {
                    mount
                        .calendar_action(tree, store, mounted, request)
                        .unwrap()
                })
                .unwrap();
            target.activate(&mut calendar);
        }
        assert_eq!(DateFormatSpec::ISO.format(calendar.month()).as_str(), month);
        assert!(publish_calendar(&mut ui.store, path, &calendar, &labels));
        assert!(
            ui.with_mount(|tree, store, _, mounted| {
                mount.project_calendar(tree, store, mounted, &calendar, &labels)
            })
            .unwrap()
        );
        present(&mut ui);
        let published = ui.store.get(path).unwrap().as_object().unwrap();
        assert_eq!(published["month"].as_str(), Some(month));
        let rows = published["rows"].as_list().unwrap();
        assert_eq!(rows.len(), months.clamp(1, 12) * 6);
        assert_eq!(
            ui.tree.semantic_node(grid).unwrap().size_of_set,
            Some(rows.len())
        );
    }
}

fn table(rows: usize) {
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(
            "@fret(1)\nexport component Main() { data_table(key: \"table\", w: 120px, h: 80px) }",
        )
        .unwrap(),
        "Main",
        (120.0, 80.0),
        &[DATA_TABLE_TAG],
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let id = ui.tree.find_by_key(ui.root(), "table").unwrap();
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mounted, delta| {
        tables.apply_delta(tree, store, Some(mounted), delta, |_, _| {});
    })
    .unwrap();
    let table = tables.get_mut(id).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 90.0)])
        .unwrap();
    table
        .table
        .set_rows((0..rows).map(|i| Row::new(i.to_string())).collect())
        .unwrap();
    table.table.set_row_height(20.0);
    table.table.set_measure_row_heights(true);
    let request = WindowRequest {
        viewport: [120.0, 20.0],
        ..Default::default()
    };
    let key = TableRowKey::Data("0".into());
    let window = table.window(&ui.tree, request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    present(&mut ui);
    let first = table.row_measurement_token(&key).unwrap();
    assert!(table.report_row_height(&ui.tree, first.clone(), 33.0));
    assert_eq!(
        table.table.window(request).content_size[1],
        rows as f64 * 20.0 + 13.0
    );
    assert!(table.table.set_column_size("name", 70.0));
    assert!(!table.report_row_height(&ui.tree, first, 90.0));
    let window = table.window(&ui.tree, request);
    table
        .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
        .unwrap();
    present(&mut ui);
    let stale = table.row_measurement_token(&key).unwrap();
    for index in [rows / 2, 0] {
        let window = table.window(
            &ui.tree,
            WindowRequest {
                scroll: [0.0, index as f64 * 20.0],
                ..request
            },
        );
        assert_eq!(window.rows[0].index, index);
        assert!(window.rows.len() <= 3);
        table
            .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
            .unwrap();
        present(&mut ui);
        assert!(!table.report_row_height(&ui.tree, stale.clone(), 90.0));
    }
    let current = table.row_measurement_token(&key).unwrap();
    assert_ne!(current.occupant_generation(), stale.occupant_generation());
    assert!(table.report_row_height(&ui.tree, current, 29.0));
    assert_eq!(
        table.table.window(request).content_size[1],
        rows as f64 * 20.0 + 9.0
    );
}
