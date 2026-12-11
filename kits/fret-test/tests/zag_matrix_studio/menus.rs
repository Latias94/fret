use fret_a11y::accesskit::{Action, Role, Toggled};
use fret_base::WriteOutcome;
use fret_core::{
    ChangeSource, KeyCode, NavDirection, NodeId, PointerId, SeatId, UiAction, layout::Direction,
    semantics::SemanticsRole,
};
use fret_data::UiValue;
use fret_test::FretTester;

use super::{
    AccessFrame, center, down, keyed, labelled_role, mount, move_to, press, reject, tick, up,
};

fn menu_bar() -> FretTester {
    let mut ui = mount(
        r#"
        import { MenuBar } from "@fret_ui/studio/components/menu_bar.fret"
        import { MenuCheckRequest, MenuEntryKind } from "@fret_ui/studio/components/context_menu.fret"
        extern grid: Bool
        extern detailed: Bool
        extern readonly detailed_key: RowKey
        action check_item(MenuCheckRequest)
        "#,
        r#"
button(a11y_label: "Canvas", key: "canvas", h: 32px)
MenuBar(menus: [
            { id: 1u64, label: "File", items: [{ id: 4u64, label: "New scene" }] },
            { id: 2u64, label: "Tools", disabled: true },
            { id: 3u64, label: "View", close_on_select: false, items: [
                { id: 5u64, label: "Unavailable", disabled: true },
                { id: 7u64, label: "Grid", kind: MenuEntryKind::Checkbox, checked: grid },
                { id: 6u64, label: "Compact", kind: MenuEntryKind::Radio, group: "density", checked: !detailed },
                { id: detailed_key, label: "Detailed", kind: MenuEntryKind::Radio, group: "density", checked: detailed },
            ] },
        ]) {
    on check(request: change) => emit check_item(change)
}
"#,
        &[
            ("grid", false.into()),
            ("detailed", false.into()),
            ("detailed_key", fret_base::RowKey::Uint(8).to_value()),
        ],
    );
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    tick(&mut ui);
    ui
}

fn menu_node(ui: &FretTester, label: &str, role: SemanticsRole) -> NodeId {
    labelled_role(ui, label, Some(role))
}

#[track_caller]
fn check_request(ui: &mut FretTester, item: NodeId, key: &UiValue, via: ChangeSource) -> UiAction {
    let [request]: [_; 1] = ui
        .take_output()
        .actions
        .try_into()
        .unwrap_or_else(|actions| panic!("expected one check request, got {actions:?}"));
    let UiAction::Trigger {
        source,
        action,
        payload: Some(UiValue::Object(fields)),
        seat: SeatId::PRIMARY,
        source_kind,
        ..
    } = &request
    else {
        panic!("expected the host's check_item request, got {request:?}")
    };
    assert_eq!(*source, item);
    assert_eq!(*source_kind, via);
    assert_eq!(
        ui.store.action_interner().resolve(*action),
        Some("check_item")
    );
    assert_eq!(fields.len(), 2);
    assert_eq!(&fields["key"], key);
    assert_eq!(fields["checked"], UiValue::Bool(true));
    request
}

#[track_caller]
fn checked(ui: &FretTester, grid: bool, detailed: bool) {
    let frame = AccessFrame::read(ui);
    for (label, sem, role, value) in [
        (
            "Grid",
            SemanticsRole::MenuItemCheckBox,
            Role::MenuItemCheckBox,
            grid,
        ),
        (
            "Compact",
            SemanticsRole::MenuItemRadio,
            Role::MenuItemRadio,
            !detailed,
        ),
        (
            "Detailed",
            SemanticsRole::MenuItemRadio,
            Role::MenuItemRadio,
            detailed,
        ),
    ] {
        let node = frame.node(menu_node(ui, label, sem));
        assert_eq!(node.role(), role);
        assert_eq!(
            node.toggled(),
            Some(if value { Toggled::True } else { Toggled::False }),
            "{label}"
        );
    }
}

fn drag_check(ui: &mut FretTester, trigger: NodeId, item: NodeId) {
    let start = center(ui, trigger);
    down(ui, start);
    ui.pump_until_settled().unwrap();
    assert_eq!(
        AccessFrame::read(ui).node(trigger).is_expanded(),
        Some(true)
    );
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_some());
    let target = center(ui, item);
    move_to(ui, start, target);
    tick(ui);
    assert!(ui.take_output().actions.is_empty());
    up(ui, target);
    tick(ui);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
}

#[test]
fn rtl_menu_bar_skips_disabled_entries_and_retries_host_checks_by_keyboard_and_press_drag() {
    for via in [ChangeSource::Keyboard, ChangeSource::Mouse] {
        let mut ui = menu_bar();
        let [file, tools, view] =
            ["File", "Tools", "View"].map(|label| menu_node(&ui, label, SemanticsRole::MenuItem));
        assert!(ui.tree.resolved_layout_direction(view).is_rtl());
        assert!(center(&ui, view)[0] < center(&ui, tools)[0]);
        assert!(center(&ui, tools)[0] < center(&ui, file)[0]);
        let native = AccessFrame::read(&ui);
        let menu = menu_node(&ui, "Main menu", SemanticsRole::MenuBar);
        assert_eq!(native.node(menu).role(), Role::MenuBar);
        assert!(native.node(tools).is_disabled());
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(keyed(&ui, "canvas")));
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(file));
        press(&mut ui, KeyCode::Arrow(NavDirection::Down));
        assert_eq!(
            ui.tree.focused(),
            Some(menu_node(&ui, "New scene", SemanticsRole::MenuItem))
        );
        press(&mut ui, KeyCode::Arrow(NavDirection::Left));
        let grid = menu_node(&ui, "Grid", SemanticsRole::MenuItemCheckBox);
        let detailed = menu_node(&ui, "Detailed", SemanticsRole::MenuItemRadio);
        let blocked = menu_node(&ui, "Unavailable", SemanticsRole::MenuItem);
        let native = AccessFrame::read(&ui);
        assert_eq!(native.node(file).is_expanded(), Some(false));
        assert_eq!(native.node(view).is_expanded(), Some(true));
        assert!(native.node(blocked).is_disabled());
        assert!(!native.node(blocked).supports_action(Action::Click));
        assert_eq!(native.update.focus, native.id(grid));
        assert!(ui.take_output().actions.is_empty());
        checked(&ui, false, false);

        let compact = menu_node(&ui, "Compact", SemanticsRole::MenuItemRadio);
        for (target, key, path, initial, updated) in [
            (grid, UiValue::U64(7), "grid", [false, false], [true, false]),
            (
                detailed,
                UiValue::U64(8),
                "detailed",
                [true, false],
                [true, true],
            ),
        ] {
            if via == ChangeSource::Keyboard && target == detailed {
                for next in [compact, detailed] {
                    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
                    assert_eq!(ui.tree.focused(), Some(next));
                }
            }
            let activate = |ui: &mut FretTester| match via {
                ChangeSource::Keyboard => {
                    assert_eq!(ui.tree.focused(), Some(target));
                    press(ui, KeyCode::Enter);
                }
                ChangeSource::Mouse => {
                    press(ui, KeyCode::Escape);
                    ui.pump_until_settled().unwrap();
                    assert_eq!(ui.tree.focused(), Some(view));
                    drag_check(ui, view, target);
                }
                _ => unreachable!(),
            };
            activate(&mut ui);
            let vetoed = check_request(&mut ui, target, &key, via);
            checked(&ui, initial[0], initial[1]);
            assert!(reject(&mut ui, &vetoed));
            tick(&mut ui);
            checked(&ui, initial[0], initial[1]);
            assert_eq!(AccessFrame::read(&ui).node(view).is_expanded(), Some(true));
            assert!(ui.take_output().actions.is_empty());

            activate(&mut ui);
            let retry = check_request(&mut ui, target, &key, via);
            assert_ne!(
                ui.base.edit_key_for_action(&vetoed),
                ui.base.edit_key_for_action(&retry)
            );
            assert!(!reject(&mut ui, &vetoed));
            checked(&ui, initial[0], initial[1]);
            let path = ui.store.path(path);
            assert!(ui.store.set(path, true.into()));
            let revision = ui.store.revision(path).unwrap();
            assert!(ui.acknowledge_base_write(
                &retry,
                WriteOutcome::Accepted {
                    canonical: true.into(),
                    revision
                }
            ));
            tick(&mut ui);
            checked(&ui, updated[0], updated[1]);
            assert!(ui.take_output().actions.is_empty());
        }
        press(&mut ui, KeyCode::Escape);
        ui.pump_until_settled().unwrap();
        let native = AccessFrame::read(&ui);
        assert_eq!(native.node(view).is_expanded(), Some(false));
        assert_eq!(native.update.focus, native.id(view));
        assert_eq!(ui.tree.focused(), Some(view));
        assert_eq!(ui.tree.pointer_capture(PointerId::Mouse), None);
        assert!(ui.take_output().actions.is_empty());
    }
}
