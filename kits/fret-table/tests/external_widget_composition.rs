#[path = "../../fret-test/tests/support/mod.rs"]
mod support;

use std::time::Duration;

use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerId, PseudoState, UiAction, UiValue,
    input::PointerPhase,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_table::{ColumnDef, DATA_TABLE_TAG, MountedTable, Tables};
use fret_test::{Finder, FretTester, check_a11y_invariants};
use fret_widgets::primitives::Primitive;

use support::{DRAG_NUMBER_TAG, DragNumber, center, key, number_edits};

fn dispatch(
    ui: &mut FretTester,
    number: &mut DragNumber,
    table: &mut MountedTable,
    divider: NodeId,
    event: InputEvent,
) -> InputResponse {
    let now = ui.elapsed();
    ui.dispatch_with(event, |tree, event, response| {
        number.input(tree, event, response, now);
        table.handle_resize_input(tree, Some((divider, "name")), event, response);
    })
}

#[test]
fn drag_number_table_and_builtin_toggle_share_one_dispatch_and_focus_chain() {
    let source = r#"
        template Main {
            box width=144 height=116 flex-direction=column {
                external_drag_number id="number" caption="Exposure" width=112 height=28
                data_table id="table" row-height=20 width=112 height=36
                host_slot id="controls" width=112 height=24
            }
        }
    "#;
    let mut store = DataStore::new();
    let exposure = store.key::<f64>("editor.exposure");
    let snap = store.key::<bool>("editor.snap");
    let _ = store.set_typed(exposure, 10.0);
    let _ = store.set_typed(snap, false);
    let mut number = DragNumber::new(exposure.id(), store.get_typed(exposure).unwrap());
    let mut tables = Tables::default();
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(source).unwrap(),
        "Main",
        (144.0, 116.0),
        &[DRAG_NUMBER_TAG, DATA_TABLE_TAG],
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    ui.sync_mount(|tree, store, mount, delta| {
        number.sync_mount(tree, store, mount, &delta);
        tables.apply_delta(tree, store, Some(mount), &delta, |_, _| {});
    })
    .unwrap();
    let [table_root] = Finder::Key("table")
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let table = tables.get_mut(table_root).unwrap();
    table
        .table
        .set_columns(vec![ColumnDef::new("name", 64.0)])
        .unwrap();
    let divider = ui.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(12.0);
            style.height = Length::Px(24.0);
            style.focusable = true;
        }),
    );
    ui.tree.append_child(table_root, divider).unwrap();
    let controls = ui.mounted().unwrap().host_slot("controls").unwrap();
    let toggle = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(controls),
            Primitive::Toggle(fret_widgets::Toggle::new(false, Some(snap.id()))),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(24.0);
            }),
        )
        .unwrap();
    let mut semantics = ui.tree.authored_semantics(toggle).cloned().unwrap();
    semantics.label = Some("Snap".into());
    ui.tree
        .node_mut(toggle)
        .and_then(|mut node| node.set_semantics(Some(semantics)))
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    let field = number.field();
    let [field_point, divider_point, toggle_point] =
        [field, divider, toggle].map(|id| center(&ui.tree, id));
    let mouse = PointerId::Mouse;
    let touch = PointerId::Touch(4);
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let press = dispatch(
        &mut ui,
        &mut number,
        table,
        divider,
        down.at(mouse, field_point),
    );
    assert_eq!(
        (press.target, press.pointer_lock),
        (Some(field), Some(true))
    );
    assert_eq!(ui.tree.focused(), Some(field));
    let press = dispatch(
        &mut ui,
        &mut number,
        table,
        divider,
        down.at(touch, divider_point),
    );
    assert_eq!((press.target, press.pointer_lock), (Some(divider), None));
    assert_eq!(ui.tree.focused(), Some(divider));
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, field);
    let resize = ui.tree.pointer_capture(touch).unwrap();
    assert_eq!(resize.target, divider);
    assert!(resize.cancel_on_escape);

    let move_number = PointerPhase::Move([8.0, 0.0]).at(mouse, toggle_point);
    assert_eq!(
        dispatch(&mut ui, &mut number, table, divider, move_number).target,
        Some(field)
    );
    assert_eq!(table.table.column("name").unwrap().size, 64.0);
    let resize_point = [divider_point[0] + 24.0, field_point[1]];
    let move_table = PointerPhase::Move([24.0, 0.0]).at(touch, resize_point);
    assert_eq!(
        dispatch(&mut ui, &mut number, table, divider, move_table).target,
        Some(divider)
    );
    assert_eq!(table.table.column("name").unwrap().size, 88.0);
    assert_eq!(
        ui.tree.semantic_node(field).unwrap().numeric.unwrap().value,
        14.0
    );

    let release = dispatch(
        &mut ui,
        &mut number,
        table,
        divider,
        up.at(mouse, toggle_point),
    );
    assert_eq!(
        (release.target, release.pointer_lock),
        (Some(field), Some(false))
    );
    assert_eq!(ui.tree.pointer_capture(mouse), None);
    assert_eq!(ui.tree.pointer_capture(touch), Some(resize));
    let release = dispatch(
        &mut ui,
        &mut number,
        table,
        divider,
        up.at(touch, resize_point),
    );
    assert_eq!(release.target, Some(divider));
    assert_eq!(ui.tree.pointer_capture(touch), None);
    assert_eq!(table.table.column("name").unwrap().size, 88.0);
    assert_eq!(ui.tree.focused(), Some(divider));
    assert!(!ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert_eq!(
        number_edits(
            &ui.take_output().actions,
            field,
            exposure.id(),
            ChangeSource::Mouse
        ),
        [
            (EditPhase::Begin, 10.0),
            (EditPhase::Live, 14.0),
            (EditPhase::Commit, 14.0),
        ]
    );

    for phase in [down, up] {
        let response = dispatch(
            &mut ui,
            &mut number,
            table,
            divider,
            phase.at(mouse, toggle_point),
        );
        assert_eq!(response.target, Some(toggle));
        assert_eq!(response.pointer_lock, None);
    }
    assert!(ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert_eq!(ui.tree.focused(), Some(toggle));
    let root = ui.root();
    assert!(!number.semantic_action(
        &mut ui.tree,
        root,
        SemanticActionRequest {
            target: toggle,
            action: SemanticsActions::ACTIVATE,
            numeric: None,
        }
    ));
    let enter = dispatch(&mut ui, &mut number, table, divider, key(KeyCode::Enter));
    assert_eq!(enter.target, Some(toggle));
    assert!(enter.consumed);
    assert!(!ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert!(!ui.tree.is_text_editing(field));
    let actions = ui.take_output().actions;
    assert_eq!(actions.len(), 2);
    for (action, (expected, kind)) in actions
        .iter()
        .zip([(true, ChangeSource::Mouse), (false, ChangeSource::Keyboard)])
    {
        assert!(
            matches!(action, UiAction::SetPath { source, path, mode: EditMode::Absolute(UiValue::Bool(value)),
            phase: EditPhase::Commit, source_kind, surface, channel: None, .. }
            if *source == toggle && *path == snap.id() && *value == expected && *source_kind == kind && *surface == ui.tree.surface_origin(root))
        );
    }
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 9);
    check_a11y_invariants(&ui.snapshot()).unwrap();
}
