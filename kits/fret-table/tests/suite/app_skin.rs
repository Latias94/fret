use std::{sync::Arc, time::Duration};

use fret_core::{
    CursorIcon, InputDeviceId, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerDispatchOptions, PointerId, PseudoState, UiValue,
    input::PointerPhase,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole, SortDirection},
};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    patch::MountOptions,
};
use fret_table::{
    CellKey, ColumnDef, ColumnPin, DATA_TABLE_TAG, Row, SelectionMode, Tables, WindowRequest,
};
use fret_test::FretTester;

const SKIN: &[u8] =
    include_bytes!("../../../fret-ui-assets/assets/fret-ui-app/components/data_table.fret");
const SKELETON: &[u8] =
    include_bytes!("../../../fret-ui-assets/assets/fret-ui-app/components/skeleton.fret");
const LIGHT: &[u8] = include_bytes!("../../../fret-ui-assets/assets/fret-ui-app/themes/light.fret");
const DARK: &[u8] = include_bytes!("../../../fret-ui-assets/assets/fret-ui-app/themes/dark.fret");
const HIGH_CONTRAST: &[u8] =
    include_bytes!("../../../fret-ui-assets/assets/fret-ui-app/themes/high_contrast.fret");

fn mount(theme: &'static [u8], body: &str) -> (FretTester, Tables) {
    let source = format!(
        r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/data_table.fret"
template Main {{
    {body}
}}
"#
    );
    let mut assets = MemoryAssetProvider::default();
    assets
        .insert("@fret-ui/app/themes/light.fret", AssetBytes::Static(theme))
        .unwrap();
    assets
        .insert(
            "@fret-ui/app/components/data_table.fret",
            AssetBytes::Static(SKIN),
        )
        .unwrap();
    assets
        .insert(
            "@fret-ui/app/components/skeleton.fret",
            AssetBytes::Static(SKELETON),
        )
        .unwrap();
    assets
        .insert(
            "test.fret",
            AssetBytes::Shared(Arc::from(source.into_bytes())),
        )
        .unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new("test.fret").unwrap()).unwrap()
    else {
        panic!("in-memory assets should load synchronously");
    };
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

#[test]
fn table_reorder_and_marquee_keep_the_starting_physical_pointer() {
    let (mut ui, mut tables) = mount(
        LIGHT,
        r#"
        DataTable(columns: [{ id: "name", label: "Name" }, { id: "qty", label: "Qty" }]) {
            root { width: 180px }
        }
        "#,
    );
    let node = keyed(&ui, "data_table_viewport");
    let [name, qty] = ["name", "qty"].map(|key| keyed(&ui, key));
    let table = tables.get_mut(node).unwrap();
    table
        .table
        .set_columns([ColumnDef::new("name", 64.0), ColumnDef::new("qty", 64.0)].into())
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
        ui.pump(Duration::ZERO).unwrap();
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
    let (start, end) = (cell(&ui, "a", "qty"), cell(&ui, "b", "name"));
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
        LIGHT,
        r#"
        DataTable(columns: [
            { id: "price", label: "Price" }, { id: "name", label: "Name" },
            { id: "qty", label: "Qty" }, { id: "total", label: "Total" },
        ]) { root { width: 142px } }
    "#,
    );
    let viewport = keyed(&ui, "data_table_viewport");
    let [name, price, qty, total] = ["name", "price", "qty", "total"].map(|key| keyed(&ui, key));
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
    let mut left = ColumnDef::new("name", 34.0);
    left.pin = ColumnPin::Left;
    let mut right = ColumnDef::new("total", 34.0);
    right.pin = ColumnPin::Right;
    table
        .table
        .set_columns(vec![
            ColumnDef::new("price", 64.0),
            left,
            ColumnDef::new("qty", 80.0),
            right,
        ])
        .unwrap();
    table
        .table
        .set_rows(
            [("high", 10), ("low", 1)]
                .map(|(key, value)| {
                    let mut row = Row::new(key);
                    row.cells.insert("price".into(), UiValue::I64(value));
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
        ui.pump(Duration::ZERO).unwrap();
        window
    };
    reconcile(&mut ui, table, request);
    let caption = ui.tree.children(price)[0];
    assert!(ui.tree.eligibility(caption).is_painted());
    for (key, heading) in [
        ("name", name),
        ("price", price),
        ("qty", qty),
        ("total", total),
    ] {
        let cell = table
            .cell_node(&CellKey {
                row: "high".into(),
                column: key.into(),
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
    assert_eq!(table.table.column("name").unwrap().size, 44.0);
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
            .find(|col| col.key == "price")
            .unwrap()
            .visible
    );
    assert!(ui.tree.bounds(price).is_none() || !ui.tree.is_available(price));
}

#[test]
fn row_and_cell_selection_remain_distinct_from_hover_and_focus_in_each_palette() {
    for theme in [LIGHT, DARK, HIGH_CONTRAST] {
        let (mut ui, _) = mount(
            theme,
            r#"
            DataTable(rows: [{ id: "row", cells: [{ id: "cell", label: "Cell" }] }])
        "#,
        );
        let row = keyed(&ui, "data_table_row");
        let cell = ui.tree.children(row)[0];
        for node in [row, cell] {
            let mut state = |state| {
                ui.with_mount(|tree, store, _, mount| {
                    assert!(mount.force_pseudo(tree, store, node, Some(state)));
                    ["bg", "inset-shadow-color", "ring-color"]
                        .map(|property| mount.active_prop(store, node, property))
                })
                .unwrap()
            };
            let [hover, _, _] = state(PseudoState::HOVERED);
            let [selected, accent, ring] = state(PseudoState::SELECTED);
            let [selected_hover, hovered_accent, _] =
                state(PseudoState::SELECTED | PseudoState::HOVERED);
            let [selected_focus, focused_accent, focus_ring] =
                state(PseudoState::SELECTED | PseudoState::FOCUS_VISIBLE);
            assert!(matches!(selected, Some(UiValue::Color(_))));
            assert_ne!(selected, hover);
            assert_eq!(selected, selected_hover);
            assert_eq!(selected, selected_focus);
            assert!(matches!(accent, Some(UiValue::Color(_))));
            assert_eq!(accent, hovered_accent);
            assert_eq!(accent, focused_accent);
            assert!(matches!(focus_ring, Some(UiValue::Color(_))));
            assert_ne!(ring, focus_ring);
            assert_ne!(accent, focus_ring);
        }
    }
}
