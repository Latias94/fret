use std::time::Duration;

use fret_a11y::{
    ActionResult,
    accesskit::{Action, Invalid, Role},
};
use fret_base::{PartId, WriteOutcome, WriteRejection};
use fret_core::{
    InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, UiAction, UiTree, input::PointerPhase, layout::ViewportMetrics,
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    patch::{EnvironmentScope, MountOptions},
};
use fret_datetime::{
    CalendarLocaleLabels, CalendarOptions, CalendarSelection, CalendarState, Date, DateFormatSpec,
    DatePickerState,
    mount::{CalendarTarget, DateTimeMount, publish_calendar, publish_date_picker},
};
use fret_grid::{GridItem, GridMounts, GridSection, GridSlot, PoolChange};
use fret_table::{
    ColumnDef, MountedTable, Row, SelectionMode, TableNodeChange, TableRowKey, Tables,
    WindowRequest,
};
use fret_test::FretTester;

use super::live_access::LiveAccess;

#[path = "../zag_matrix_game_hud/calendar.rs"]
mod calendar_appearance;

const SIZE: (f32, f32) = (480.0, 476.0);

fn mount(source: &'static str, store: DataStore, high_contrast: bool) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(source);
    let mut env = SurfaceEnvironment::new(ViewportMetrics::new(SIZE.into()), 96.0, 1.0);
    env.high_contrast = high_contrast;
    env.reduced_motion = Some(true);
    FretTester::mount_with_options(
        blueprint,
        "Main",
        SIZE,
        &super::tags(),
        store,
        MountOptions {
            track_changes: true,
            environment: EnvironmentScope::Initial(env),
            ..Default::default()
        },
    )
    .unwrap()
}

fn present(ui: &mut FretTester) {
    ui.pump(Duration::from_millis(16)).unwrap();
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn point(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(node).unwrap();
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

fn key(code: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, modifiers),
        repeat: false,
    }
}

fn press(ui: &mut FretTester, code: KeyCode, modifiers: Modifiers) -> InputResponse {
    let event = key(code, modifiers);
    let InputEvent::KeyDown { stroke, .. } = &event else {
        unreachable!()
    };
    let response = ui.dispatch(event.clone());
    ui.dispatch(InputEvent::KeyUp {
        stroke: stroke.clone(),
    });
    response
}

fn click(ui: &mut FretTester, node: NodeId) -> Option<NodeId> {
    let point = point(ui, node);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    ui.tree.input_activation()
}

fn bind_date(ui: &mut FretTester, tag: &str) -> DateTimeMount {
    ui.with_mount(|tree, _, _, mounted| {
        let node = mounted
            .live_nodes()
            .find(|&node| mounted.tag(node) == Some(tag))
            .unwrap();
        DateTimeMount::bind(tree, mounted, node).unwrap()
    })
    .unwrap()
}

fn date_part(mount: &DateTimeMount, name: &'static str) -> NodeId {
    mount.parts().part(PartId(name)).unwrap()
}

fn publish_date(store: &mut DataStore, picker: &DatePickerState, labels: &CalendarLocaleLabels) {
    let view = store.path("date");
    publish_date_picker(store, view, picker);
    let month = store.path("month");
    publish_calendar(store, month, picker.calendar(), labels);
}

#[test]
fn date_picker_keyboard_and_pointer_replay_navigation_veto_and_validation() {
    let last_december = Date::new(Date::MAX.year(), 12, 14).unwrap();
    let labels = CalendarLocaleLabels::default();
    let mut calendar = CalendarState::new(last_december, CalendarOptions::default());
    assert!(calendar.set_selection(CalendarSelection::Single(last_december)));
    let mut picker = DatePickerState::new(calendar, DateFormatSpec::ISO);
    let mut store = DataStore::new();
    publish_date(&mut store, &picker, &labels);
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { DatePicker, DatePickerView } from "@fret_ui/app/components/date_picker.fret"

import { CalendarView } from "@fret_ui/app/components/calendar.fret"

extern readonly date: DatePickerView = "date"

extern readonly month: CalendarView = "month"

export component Main() {
    col(w: 100%, h: 100%, pad: 12px) {
        DatePicker(view: date, calendar_view: month, label: "Visit date")
    }
}
"#,
        store,
        true,
    );
    present(&mut ui);
    let mut date = bind_date(&mut ui, "date_picker");
    let mut calendar = bind_date(&mut ui, "calendar");
    let [input, trigger, dialog] =
        ["input", "trigger", "dialog"].map(|name| date_part(&date, name));
    let grid = date_part(&calendar, "grid");
    assert!(date.bind_date_picker_open(&ui.tree, &mut picker));
    let project = |ui: &mut FretTester,
                   date: &mut DateTimeMount,
                   calendar: &mut DateTimeMount,
                   picker: &DatePickerState| {
        publish_date(&mut ui.store, picker, &labels);
        ui.pump_with_mount_deltas(Duration::from_millis(16), |tree, _, mount, delta| {
            date.sync(tree, mount, delta);
            calendar.sync(tree, mount, delta);
        })
        .unwrap();
        assert!(date.project_date_picker(&mut ui.tree, picker));
        ui.with_mount(|tree, store, _, mounted| {
            assert!(calendar.project_calendar(tree, store, mounted, picker.calendar(), &labels));
        })
        .unwrap();
        ui.pump_until_settled().unwrap();
    };
    project(&mut ui, &mut date, &mut calendar, &picker);
    press(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(input));
    press(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(trigger));
    let mut live = LiveAccess::new(&ui);
    assert_eq!(live.node(input).data().is_expanded(), Some(false));
    assert!(live.node(input).data().controls().is_empty());
    for keyboard in [true, false] {
        let activated = if keyboard {
            let stroke = KeyStroke::logical(KeyCode::Enter, Modifiers::default());
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            });
            let activated = ui.tree.input_activation();
            ui.dispatch(InputEvent::KeyUp { stroke });
            activated
        } else {
            click(&mut ui, trigger)
        };
        assert_eq!(activated, Some(trigger));
        assert!(picker.open_calendar().handled);
        assert!(!picker.is_open());
        let request = picker.open_request().unwrap();
        assert!(
            date.settle_date_picker_open(&ui.tree, &mut picker, request, true)
                .unwrap()
                .handled
        );
        project(&mut ui, &mut date, &mut calendar, &picker);
        live.replay(&ui);
        let dialog_id = live.id(dialog);
        assert_eq!(live.node(input).data().controls(), &[dialog_id]);
        assert_eq!(live.node(trigger).data().is_expanded(), Some(true));
        assert_eq!(live.node(dialog).role(), Role::Dialog);
        let [previous, next] =
            ["previous_month", "next_month"].map(|name| date_part(&calendar, name));
        assert!(live.node(next).data().is_disabled());
        assert_eq!(click(&mut ui, next), None);

        assert_eq!(click(&mut ui, previous), Some(previous));
        let target = ui
            .with_mount(|tree, store, _, mount| {
                calendar
                    .calendar_target(tree, store, mount, previous)
                    .unwrap()
            })
            .unwrap();
        assert_eq!(
            target,
            CalendarTarget::Page {
                forward: false,
                larger: false
            }
        );
        assert!(target.activate_picker(&mut picker).handled);
        project(&mut ui, &mut date, &mut calendar, &picker);
        assert!(ui.tree.set_focus_in(ui.root(), grid));
        let focused = picker.calendar().focused_date();
        let nav = KeyCode::Arrow(NavDirection::Right);
        assert_eq!(
            press(&mut ui, nav.clone(), Modifiers::default()).target,
            Some(grid)
        );
        assert!(
            picker
                .handle_calendar_key(&nav, Modifiers::default(), false)
                .handled
        );
        assert_ne!(picker.calendar().focused_date(), focused);
        let next_page = KeyCode::PageDown;
        assert_eq!(
            press(&mut ui, next_page.clone(), Modifiers::default()).target,
            Some(grid)
        );
        assert!(
            picker
                .handle_calendar_key(&next_page, Modifiers::default(), false)
                .handled
        );
        project(&mut ui, &mut date, &mut calendar, &picker);
        live.replay(&ui);
        assert!(live.node(grid).data().active_descendant().is_some());

        for accept in [false, true] {
            assert!(press(&mut ui, KeyCode::Escape, Modifiers::default()).consumed);
            let [attempt]: [_; 1] = ui
                .tree
                .drain_dismiss_attempts()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert_eq!(attempt.root, dialog);
            assert!(
                date.settle_date_picker_dismissal(&mut ui.tree, &mut picker, attempt, accept)
                    .unwrap()
                    .handled
            );
            project(&mut ui, &mut date, &mut calendar, &picker);
            live.replay(&ui);
            if accept {
                assert_eq!(ui.tree.focused(), Some(trigger));
                assert_eq!(live.node(trigger).data().is_expanded(), Some(false));
                assert!(live.node(input).data().controls().is_empty());
                assert!(live.by_id(dialog_id).is_none());
                assert_eq!(
                    live.action(&mut ui, dialog_id, Action::Click),
                    ActionResult::Ignored
                );
            } else {
                assert_eq!(ui.tree.focused(), Some(grid));
                assert_eq!(live.node(input).data().controls(), &[dialog_id]);
                assert_eq!(live.node(input).data().is_expanded(), Some(true));
            }
        }
    }
    assert!(ui.tree.set_focus_in(ui.root(), input));
    let length = picker.draft().len();
    assert!(ui.tree.set_text_selection_utf16(input, [0, length]));
    assert!(
        ui.dispatch(InputEvent::TextCommit("2025-02-29".into()))
            .consumed
    );
    let draft = date.editor_text(&ui.tree).unwrap();
    assert_eq!(draft, "2025-02-29");
    assert!(picker.input(draft).handled);
    assert_eq!(
        press(&mut ui, KeyCode::Enter, Modifiers::default()).target,
        Some(input)
    );
    assert!(
        picker
            .handle_key(&KeyCode::Enter, Modifiers::default())
            .handled
    );
    project(&mut ui, &mut date, &mut calendar, &picker);
    live.replay(&ui);
    let error = keyed(&ui, "date_picker_error");
    assert_eq!(live.node(input).data().invalid(), Some(Invalid::True));
    assert_eq!(
        live.node(input).data().error_message(),
        Some(live.id(error))
    );
    assert_eq!(live.node(error).role(), Role::Alert);
}

fn row_key(index: usize) -> String {
    format!("row-{index:02}")
}

fn row_node(table: &MountedTable, index: usize) -> Option<NodeId> {
    table.row_node(&TableRowKey::Data(row_key(index).as_str().into()))
}

#[test]
fn official_data_table_skips_disabled_rows_cancels_marquee_and_retires_scrolled_ids() {
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { DataTable } from "@fret_ui/app/components/data_table.fret"

export component Main() {
    col(w: 100vw, h: 100vh) {
        DataTable(columns: [{ id: 1u64, label: "Name" }], viewport_height: 120)
    }
}
"#,
        DataStore::new(),
        false,
    );
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    let viewport = keyed(&ui, "data_table_viewport");
    let bounds = ui.tree.bounds(viewport).unwrap();
    let table = tables.get_mut(viewport).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new(
            fret_base::RowKey::Uint(1).focus_key(),
            180.0,
        )])
        .unwrap();
    table
        .table
        .set_rows(
            (0..80)
                .map(|index| Row::new(row_key(index).as_str()))
                .collect(),
        )
        .unwrap();
    table
        .table
        .set_selection_mode(SelectionMode::Multiple, SelectionMode::Single);
    let bind = |tree: &mut UiTree, change: TableNodeChange<'_>| match change {
        TableNodeChange::Row(fret_table::PoolChange::Bind {
            key: TableRowKey::Data(key),
            node,
            ..
        }) => {
            tree.set_pseudo_state(node, fret_core::PseudoState::DISABLED, key == "row-01");
        }
        TableNodeChange::Cell(fret_table::PoolChange::Bind { key, node, .. }) => {
            tree.node_mut(node)
                .unwrap()
                .set_text(key.row.as_str())
                .unwrap();
        }
        _ => {}
    };
    let request = WindowRequest {
        viewport: [f64::from(bounds.width), f64::from(bounds.height)],
        ..Default::default()
    };
    let window = table.table.window(request);
    table.reconcile_nodes(&mut ui.tree, &window, bind).unwrap();
    present(&mut ui);
    let [first, disabled, third] = [0, 1, 2].map(|index| row_node(table, index).unwrap());
    let mut live = LiveAccess::new(&ui);
    let first_id = live.id(first);
    assert!(live.node(disabled).data().is_disabled());
    assert!(row_node(table, 79).is_none());
    assert!(ui.tree.set_focus_in(ui.root(), first));
    let navigate = key(KeyCode::Arrow(NavDirection::Down), Modifiers::default());
    assert!(table.handle_row_key(&mut ui.tree, &window, &navigate));
    table.reconcile_nodes(&mut ui.tree, &window, bind).unwrap();
    present(&mut ui);
    table.settle_focus(&mut ui.tree);
    assert_eq!(ui.tree.focused(), Some(third));
    assert!(table.table.select_row("row-00", false, false));
    let first_point = point(&ui, third);
    let last_point = [first_point[0] + 20.0, first_point[1] + 24.0];
    assert_eq!(
        ui.tree.hit_test(ui.root(), first_point),
        Some(third),
        "the marquee should start on the third row at {first_point:?} within {bounds:?}; row={:?}, painted={}, style={:?}",
        ui.tree.visual_bounds(third),
        ui.tree.is_painted(third),
        ui.tree.style(third)
    );
    let mut route = |ui: &mut FretTester, event| {
        ui.dispatch_with(event, |tree, event, response| {
            table.handle_input(tree, event, response);
        });
    };
    route(
        &mut ui,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, first_point),
    );
    route(
        &mut ui,
        PointerPhase::Move([20.0, 24.0]).at(PointerId::Mouse, last_point),
    );
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_some());
    route(&mut ui, key(KeyCode::Escape, Modifiers::default()));
    route(
        &mut ui,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, last_point),
    );
    assert!(table.marquee().is_none());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(table.table.row_selection().len(), 1);
    assert!(table.table.row_selection().contains("row-00"));

    assert!(ui.tree.set_focus_in(ui.root(), third));
    assert!(table.handle_row_key(
        &mut ui.tree,
        &window,
        &key(KeyCode::End, Modifiers::default())
    ));
    let offset = table.take_scroll_request_in(&ui.tree).unwrap();
    assert!(offset > 0.0);
    let tail = table.table.window(WindowRequest {
        scroll: [0.0, offset],
        ..request
    });
    table.reconcile_nodes(&mut ui.tree, &tail, bind).unwrap();
    present(&mut ui);
    table.settle_focus(&mut ui.tree);
    live.replay(&ui);
    assert_eq!(ui.tree.focused(), row_node(table, 79));
    assert!(row_node(table, 0).is_none());
    assert!(live.by_id(first_id).is_none());
    assert_eq!(
        live.action(&mut ui, first_id, Action::Click),
        ActionResult::Ignored
    );
}

fn sync_grid(ui: &mut FretTester, grids: &mut GridMounts, viewport: NodeId) {
    grids
        .get_mut(viewport)
        .unwrap()
        .sync_nodes(&mut ui.tree, viewport, &[], |tree, change| {
            if let PoolChange::Bind {
                key: GridSlot::Item(key),
                node,
                ..
            } = change
            {
                let fret_base::RowKey::Uint(index) = *key else {
                    panic!("expected numeric grid key: {key:?}")
                };
                tree.node_mut(node)
                    .unwrap()
                    .set_text(format!("row-{index:02}"))
                    .unwrap();
                tree.set_pseudo_state(node, fret_core::PseudoState::DISABLED, index == 1);
            }
        })
        .unwrap();
    present(ui);
}

#[test]
fn official_data_grid_skips_disabled_tiles_and_keeps_host_selection_after_veto() {
    let mut store = DataStore::new();
    let picked = store.path("picked");
    assert!(store.set(picked, 0_u64.into()));
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { DataGrid } from "@fret_ui/app/components/data_grid.fret"

extern picked: RowKey?

export component Main() {
    DataGrid(selection <=> picked, tile_width: 60, tile_height: 32, viewport_height: 96, overscan: 0, w: 94px)
}
"#,
        store,
        false,
    );
    let mut grids = GridMounts::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        assert!(
            grids
                .apply_delta(tree, store, Some(mount), delta, |_, _| {})
                .is_empty()
        );
    })
    .unwrap();
    let viewport = keyed(&ui, "data_grid_viewport");
    let bounds = ui.tree.bounds(viewport).unwrap();
    let grid = grids.get_mut(viewport).unwrap();
    grid.set_viewport([f64::from(bounds.width), f64::from(bounds.height)])
        .unwrap();
    grid.set_sections(vec![GridSection {
        category: None,
        items: (0..80)
            .map(|index| GridItem {
                key: fret_base::RowKey::Uint(index),
                value: UiValue::U64(index),
            })
            .collect(),
    }])
    .unwrap();
    sync_grid(&mut ui, &mut grids, viewport);
    let tile = |grids: &GridMounts, index| {
        grids
            .get(viewport)
            .unwrap()
            .node(&GridSlot::Item(fret_base::RowKey::Uint(index)))
    };
    let [first, disabled, third] = [0, 1, 2].map(|index| tile(&grids, index).unwrap());
    let mut live = LiveAccess::new(&ui);
    let first_id = live.id(first);
    assert!(live.node(disabled).data().is_disabled());
    assert_eq!(live.node(first).data().is_selected(), Some(true));
    assert!(tile(&grids, 79).is_none());
    let dispatch = |ui: &mut FretTester, grids: &mut GridMounts, event: InputEvent| {
        let mut response = ui.dispatch_raw(event.clone());
        grids.handle_selection_input(&mut ui.tree, &mut ui.store, viewport, &event, &mut response);
    };
    let send_key = |ui: &mut FretTester, grids: &mut GridMounts, code, modifiers| {
        let stroke = KeyStroke::logical(code, modifiers);
        dispatch(
            ui,
            grids,
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
        );
        dispatch(ui, grids, InputEvent::KeyUp { stroke });
        sync_grid(ui, grids, viewport);
    };
    assert!(ui.tree.set_focus_in(ui.root(), viewport));
    for _ in 0..2 {
        send_key(
            &mut ui,
            &mut grids,
            KeyCode::Arrow(NavDirection::Down),
            Modifiers::default(),
        );
    }
    live.replay(&ui);
    assert_eq!(
        live.node(viewport).data().active_descendant(),
        Some(live.id(third))
    );
    assert!(ui.take_output().actions.is_empty());
    send_key(&mut ui, &mut grids, KeyCode::Space, Modifiers::default());
    let [begin, proposal]: [UiAction; 2] = ui.take_output().actions.try_into().unwrap();
    assert!(matches!(
        (&begin, &proposal),
        (
            UiAction::SetPath { path: baseline, phase: fret_core::EditPhase::Begin, tx: started, .. },
            UiAction::SetPath { path, phase: fret_core::EditPhase::Commit, mode: fret_core::EditMode::Absolute(value), tx, .. },
        ) if *baseline == picked && *path == picked && tx == started && *value == UiValue::U64(2)
    ));
    let edit = grids.selection_edit_key(&proposal).unwrap();
    assert!(grids.acknowledge_selection_write(
        &mut ui.tree,
        viewport,
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Keep the first tile".into()
        })
    ));
    sync_grid(&mut ui, &mut grids, viewport);
    live.replay(&ui);
    assert_eq!(ui.store.get(picked), Some(&UiValue::U64(0)));
    assert_eq!(live.node(first).data().is_selected(), Some(true));
    assert_eq!(live.node(third).data().is_selected(), Some(false));
    let end = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    send_key(&mut ui, &mut grids, KeyCode::End, end);
    live.replay(&ui);
    let last = tile(&grids, 79).expect("virtual tail tile");
    assert_eq!(
        live.node(viewport).data().active_descendant(),
        Some(live.id(last))
    );
    assert!(grids.get(viewport).unwrap().scroll_offset()[1] > 0.0);
    assert!(tile(&grids, 0).is_none());
    assert!(live.by_id(first_id).is_none());
    assert_eq!(
        live.action(&mut ui, first_id, Action::Click),
        ActionResult::Ignored
    );
}
