#[path = "../../../fret-test/tests/support/mod.rs"]
mod support;

use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, WriteOutcome};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, KeyCode, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerId, PseudoState, UiAction, UiTree, UiValue,
    input::PointerPhase,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{DataStore, PathKey, parse_blueprint, patch::MountOptions};
use fret_table::{ColumnDef, DATA_TABLE_TAG, MountedTable, Tables};
use fret_test::{Finder, FretTester, check_a11y_invariants};

use support::{DRAG_NUMBER_TAG, DragNumber, center, key, number_edits};

fn dispatch(
    ui: &mut FretTester,
    controls: &mut BaseRuntime,
    number: &mut DragNumber,
    table: &mut MountedTable,
    divider: NodeId,
    event: InputEvent,
) -> InputResponse {
    let root = ui.root();
    let mut response = controls.dispatch(
        &mut ui.tree,
        &mut ui.store,
        root,
        event.clone(),
        Default::default(),
    );
    let now = ui.elapsed();
    number.input(&mut ui.tree, &event, &mut response, now);
    table.handle_resize_input(&mut ui.tree, Some((divider, "name")), &event, &mut response);
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock);
    response
}

fn accept_toggle_write(
    ui: &mut FretTester,
    controls: &mut BaseRuntime,
    snap: PathKey<bool>,
    expected: bool,
) -> UiAction {
    let [begin, commit]: [_; 2] = ui.take_output().actions.try_into().unwrap();
    assert!(matches!(
        begin,
        UiAction::SetPath {
            phase: EditPhase::Begin,
            ..
        }
    ));
    let write = controls.edit_key_for_action(&commit).unwrap();
    assert!(ui.store.set_typed(snap, expected));
    let revision = ui.store.revision(snap.id()).unwrap();
    assert!(controls.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        write,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(expected),
            revision,
        },
    ));
    commit
}

#[test]
fn drag_number_table_and_builtin_toggle_share_one_dispatch_and_focus_chain() {
    let source = r#"@fret(1)

        extern snap: Bool = "editor.snap"
        component Exposure() wraps headless::ExternalDragNumber {
            frame(key: "number", caption: "Exposure", w: 112px, h: 28px)
        }
        component TableViewport() wraps headless::DataTable {
            scroll_view(key: "table", row_height: 20px, w: 112px, h: 36px, axis: .y)
        }
        component SnapToggle(inout! checked: Bool) wraps headless::Toggle {
            frame(key: "snap", value <=> checked, w: 112px, h: 24px) {
                frame &snap_trigger(key: "snap_trigger", w: 100px, h: 24px, a11y_label: "Snap")
                    as part trigger
            }
        }
        export component Main() {
            col(w: 144px, h: 116px) {
                Exposure &number()
                TableViewport &table()
                SnapToggle(checked <=> snap)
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
    let mut tree = UiTree::new();
    let mut controls = BaseRuntime::default();
    let tags = [CONTROL_TAGS, &[DRAG_NUMBER_TAG, DATA_TABLE_TAG]].concat();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&tags)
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
    let root = mount.root();
    controls.attach(&mut tree, &mut store, &mount).unwrap();
    let delta = mount.take_delta(&mut store);
    number.sync_mount(&mut tree, &store, &mount, &delta);
    tables.apply_delta(&mut tree, &store, Some(&mount), &delta, |_, _| {});
    let toggle_control = tree.find_by_key(root, "snap").unwrap();
    let toggle = tree.find_by_key(root, "snap_trigger").unwrap();
    let mut ui = FretTester::new(tree, store, root, (144.0, 116.0));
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
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    ui.tree.append_child(table_root, divider).unwrap();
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
        &mut controls,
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
        &mut controls,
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
        dispatch(
            &mut ui,
            &mut controls,
            &mut number,
            table,
            divider,
            move_number
        )
        .target,
        Some(field)
    );
    assert_eq!(table.table.column("name").unwrap().size, 64.0);
    let resize_point = [divider_point[0] + 24.0, field_point[1]];
    let move_table = PointerPhase::Move([24.0, 0.0]).at(touch, resize_point);
    assert_eq!(
        dispatch(
            &mut ui,
            &mut controls,
            &mut number,
            table,
            divider,
            move_table
        )
        .target,
        Some(divider)
    );
    assert_eq!(table.table.column("name").unwrap().size, 88.0);
    assert_eq!(
        ui.tree.semantic_node(field).unwrap().numeric.unwrap().value,
        14.0
    );

    let release = dispatch(
        &mut ui,
        &mut controls,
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
        &mut controls,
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
            &mut controls,
            &mut number,
            table,
            divider,
            phase.at(mouse, toggle_point),
        );
        assert_eq!(response.target, Some(toggle));
        assert_eq!(response.pointer_lock, None);
    }
    let pointer_commit = accept_toggle_write(&mut ui, &mut controls, snap, true);
    assert!(ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert_eq!(ui.tree.focused(), Some(toggle));
    let root = ui.root();
    let request = SemanticActionRequest::new(&ui.tree, toggle, SemanticsActions::ACTIVATE, None);
    assert!(!number.semantic_action(&mut ui.tree, root, request));
    let enter = dispatch(
        &mut ui,
        &mut controls,
        &mut number,
        table,
        divider,
        key(KeyCode::Enter),
    );
    assert_eq!(enter.target, Some(toggle));
    assert!(enter.consumed);
    let keyboard_commit = accept_toggle_write(&mut ui, &mut controls, snap, false);
    assert!(!ui.tree.pseudo_state(toggle).contains(PseudoState::CHECKED));
    assert!(!ui.tree.is_text_editing(field));
    for (action, (expected, kind)) in [pointer_commit, keyboard_commit]
        .iter()
        .zip([(true, ChangeSource::Mouse), (false, ChangeSource::Keyboard)])
    {
        assert!(
            matches!(action, UiAction::SetPath { source, path, mode: EditMode::Absolute(UiValue::Bool(value)),
            phase: EditPhase::Commit, source_kind, surface, channel: None, .. }
            if *source == toggle_control && *path == snap.id() && *value == expected && *source_kind == kind && *surface == ui.tree.surface_origin(root))
        );
    }
    assert_eq!(ui.pump(Duration::ZERO).unwrap().stats.input_events, 9);
    check_a11y_invariants(&ui.snapshot()).unwrap();
}
