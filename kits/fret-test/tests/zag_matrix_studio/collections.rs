use std::{sync::Arc, time::Duration};

use fret_a11y::accesskit::{Action, Role};
use fret_base::{ControlId, TreeRow, TreeViewSkin};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputEvent, KeyCode, NavDirection, NodeId, PointerId,
    PseudoState, SeatId, UiAction,
    input::{DragKindId, DropTarget, DropZone, PointerPhase},
    layout::Direction,
    semantics::SemanticsRole,
};
use fret_data::UiValue;
use fret_render::BorderStyle;
use fret_test::{FretTester, assert_retained_topology};

use super::{
    AccessFrame, center, click, down, keyed, labelled, labelled_role, mount, move_to, press,
    replace_text, tick, up,
};

const OUTLINE: &str = r#"
import "@fret-ui/studio/components/tree_outliner.fret"
extern selected: Value
action rename_object(Object) = "studio.rename-object"
action move_objects(Object) = "studio.move-objects"
"#;

fn outliner(selected: &[&str]) -> (FretTester, ControlId) {
    let mut ui = mount(
        OUTLINE,
        r#"
        TreeOutliner(selection <=> selected, view_height: 160) {
            on rename(request) => emit rename_object(request)
            on drop(request) => emit move_objects(request)
        }
        button("Outside A") { key: "outside-a"; width: 144px; height: 32px }
        button("Outside B") { key: "outside-b"; width: 144px; height: 32px }
        "#,
        &[(
            "selected",
            UiValue::List(selected.iter().copied().map(UiValue::from).collect()),
        )],
    );
    let control = ui.base.control(keyed(&ui, "outline")).unwrap();
    ui.with_mount(|tree, store, base, mount| {
        base.set_tree_view_skin(
            tree,
            store,
            mount,
            control,
            TreeViewSkin::new(Arc::clone(mount.module()), "TreeOutlinerRow", 8)
                .with_drag_kind(DragKindId(41)),
        )
        .unwrap();
        base.set_tree_view_rows(tree, store, control, outliner_rows("Camera"))
            .unwrap();
    })
    .unwrap();
    tick(&mut ui);
    tick(&mut ui);
    (ui, control)
}

fn outliner_rows(camera_label: &str) -> [TreeRow; 4] {
    [
        TreeRow {
            expanded: true,
            ..TreeRow::new("camera", camera_label)
        },
        TreeRow {
            parent: Some("camera".into()),
            ..TreeRow::new("lens", "Lens")
        },
        TreeRow::new("light", "Light"),
        TreeRow::new("world", "World"),
    ]
}

fn row(ui: &FretTester, control: ControlId, key: &str) -> NodeId {
    ui.base
        .tree_view(control)
        .unwrap()
        .row_node(key)
        .expect("mounted outliner row")
}

#[test]
fn rtl_asset_picker_waits_for_host_open_and_escapes_to_its_default_trigger() {
    for keyboard in [true, false] {
        let mut ui = mount(
            r#"
            import "@fret-ui/studio/components/asset_picker_popover.fret"
            extern shown: Bool
            extern query: String
            action show()
            action choose_asset(RowKey)
            "#,
            r#"
            button("Before") { key: "before"; height: 28px }
            AssetPickerPopover(open <=> shown, query <=> query, label: "Texture", can_clear: false) {
                on open => emit show()
                on pick(id) => emit choose_asset(id)
            }
            "#,
            &[("shown", false.into()), ("query", "".into())],
        );
        ui.store.set_system_locale(Some("ar"), Direction::Rtl);
        let trigger = keyed(&ui, "asset-field");
        let results = keyed(&ui, "asset_picker_results");
        let panel = keyed(&ui, "asset-picker-panel");
        let control = ui.base.control(results).unwrap();
        ui.with_mount(|tree, store, base, mount| {
            base.set_tree_view_rows(
                tree,
                store,
                control,
                [
                    TreeRow {
                        disabled: true,
                        ..TreeRow::new("locked", "Locked texture")
                    },
                    TreeRow::new("linen", "Linen"),
                ],
            )
            .unwrap();
            base.set_tree_view_skin(
                tree,
                store,
                mount,
                control,
                TreeViewSkin::new(Arc::clone(mount.module()), "AssetPickerRow", 8),
            )
            .unwrap();
        })
        .unwrap();
        tick(&mut ui);
        assert!(ui.tree.resolved_layout_direction(trigger).is_rtl());
        assert_eq!(
            AccessFrame::read(&ui).node(trigger).is_expanded(),
            Some(false)
        );
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(keyed(&ui, "before")));
        if keyboard {
            press(&mut ui, KeyCode::Tab);
            assert_eq!(ui.tree.focused(), Some(trigger));
            press(&mut ui, KeyCode::Enter);
        } else {
            click(&mut ui, trigger);
        }
        let requests = ui.take_output().actions;
        assert!(
            matches!(requests.as_slice(), [UiAction::Trigger { action, source, seat: SeatId::PRIMARY, .. }]
            if *source == trigger && ui.store.action_interner().resolve(*action) == Some("show")),
            "{requests:?}"
        );
        for _ in 0..3 {
            tick(&mut ui);
            assert_eq!(ui.tree.focused(), Some(trigger));
            assert!(!ui.tree.layers().contains(panel));
            assert_eq!(
                AccessFrame::read(&ui).node(trigger).is_expanded(),
                Some(false)
            );
            assert!(ui.take_output().actions.is_empty());
        }

        let shown = ui.store.path("shown");
        assert!(ui.store.set(shown, true.into()));
        ui.pump_until_settled().unwrap();
        let search = labelled(&ui, "Search assets");
        let access = AccessFrame::read(&ui);
        assert_eq!(access.node(trigger).is_expanded(), Some(true));
        assert_eq!(access.update.focus, access.id(search));
        assert!(ui.tree.layers().contains(panel));
        let [locked, linen] = ["locked", "linen"].map(|key| row(&ui, control, key));
        assert!(ui.tree.resolved_layout_direction(locked).is_rtl());
        assert!(access.node(locked).is_disabled());
        assert!(!access.node(locked).supports_action(Action::Click));
        assert!(!access.node(linen).is_disabled());
        assert_ne!(
            ui.tree.style(locked).unwrap().background,
            ui.tree.style(linen).unwrap().background
        );
        let caption = |node| ui.tree.style(ui.tree.children(node)[0]).unwrap().text_color;
        assert_ne!(caption(locked), caption(linen));

        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(results));
        press(&mut ui, KeyCode::Home);
        let access = AccessFrame::read(&ui);
        assert_eq!(
            access.node(results).active_descendant(),
            Some(access.id(linen))
        );
        click(&mut ui, locked);
        assert!(ui.take_output().actions.is_empty());
        assert_eq!(ui.tree.focused(), Some(results));
        let access = AccessFrame::read(&ui);
        assert_eq!(
            access.node(results).active_descendant(),
            Some(access.id(linen))
        );
        press(&mut ui, KeyCode::Enter);
        let picks = ui.take_output().actions;
        assert!(
            matches!(picks.as_slice(), [UiAction::Trigger { action, payload: Some(key), seat: SeatId::PRIMARY, .. }]
            if ui.store.action_interner().resolve(*action) == Some("choose_asset") && key.as_str() == Some("linen")),
            "{picks:?}"
        );

        press(&mut ui, KeyCode::Escape);
        let requests = ui.take_output().actions;
        assert!(
            matches!(requests.as_slice(), [UiAction::SetPath {
            path, mode: EditMode::Absolute(UiValue::Bool(false)), phase: EditPhase::Commit, ..
        }] if *path == shown),
            "{requests:?}"
        );
        assert!(ui.store.set(shown, false.into()));
        ui.pump_until_settled().unwrap();
        let access = AccessFrame::read(&ui);
        assert_eq!(access.node(trigger).is_expanded(), Some(false));
        assert_eq!(access.update.focus, access.id(trigger));
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert!(!ui.tree.layers().contains(panel));
        assert!(ui.take_output().actions.is_empty());
    }
}

#[test]
fn default_asset_picker_trigger_proposes_close_on_click_and_keyboard_retry() {
    for keyboard in [true, false] {
        let mut ui = mount(
            r#"
import "@fret-ui/studio/components/asset_picker_popover.fret"
extern shown: Bool
state query: String = ""
action show()
"#,
            r#"
AssetPickerPopover(open <=> shown, query <=> query) { on open => emit show() }
"#,
            &[("shown", false.into())],
        );
        let shown = ui.store.path("shown");
        let trigger = keyed(&ui, "asset-field");
        let panel = keyed(&ui, "asset-picker-panel");
        click(&mut ui, trigger);
        assert!(matches!(
            ui.take_output().actions.as_slice(),
            [UiAction::Trigger { action, .. }] if ui.store.action_interner().resolve(*action) == Some("show")
        ));
        assert!(ui.store.set(shown, true.into()));
        ui.pump_until_settled().unwrap();
        let search = labelled(&ui, "Search assets");
        assert_eq!(ui.tree.focused(), Some(search));
        for accept_close in [false, true] {
            if keyboard {
                assert!(ui.tree.set_focus_in(ui.root(), trigger));
                press(&mut ui, KeyCode::Enter);
            } else {
                let point = center(&ui, trigger);
                for phase in [
                    PointerPhase::Down(fret_core::PointerButton::Primary),
                    PointerPhase::Up(fret_core::PointerButton::Primary),
                ] {
                    assert_eq!(
                        ui.dispatch(phase.at(PointerId::Mouse, point)).target,
                        Some(trigger),
                        "{phase:?}"
                    );
                }
                tick(&mut ui);
            }
            let actions = ui.take_output().actions;
            assert!(
                matches!(actions.as_slice(), [UiAction::SetPath {
                    path, mode: EditMode::Absolute(UiValue::Bool(false)), phase: EditPhase::Commit, ..
                }] if *path == shown),
                "keyboard={keyboard}, accept={accept_close}: {actions:?}"
            );
            assert!(ui.tree.layers().contains(panel));
            assert_eq!(
                AccessFrame::read(&ui).node(trigger).is_expanded(),
                Some(true)
            );
            if accept_close {
                assert!(ui.tree.set_focus_in(ui.root(), search));
                assert!(ui.store.set(shown, false.into()));
                ui.pump_until_settled().unwrap();
                assert_eq!(ui.tree.focused(), Some(trigger));
                assert!(!ui.tree.layers().contains(panel));
                assert_eq!(
                    AccessFrame::read(&ui).node(trigger).is_expanded(),
                    Some(false)
                );
            } else {
                tick(&mut ui);
                assert_eq!(ui.store.get(shown), Some(&UiValue::Bool(true)));
                assert!(ui.tree.layers().contains(panel));
            }
            assert!(ui.take_output().actions.is_empty());
        }
    }
}

#[test]
fn outliner_keeps_multi_selection_when_primary_focus_dims_and_the_other_seat_moves() {
    const PEER: SeatId = SeatId(2);
    let (mut ui, control) = outliner(&["camera", "light"]);
    let root = ui.root();
    let outline = keyed(&ui, "outline");
    let [camera, light] = ["camera", "light"].map(|key| row(&ui, control, key));
    let header = keyed(&ui, "header");
    let outside_a = keyed(&ui, "outside-a");
    let outside_b = keyed(&ui, "outside-b");
    assert!(ui.tree.set_focus_for_seat(root, PEER, outside_a));
    assert!(ui.tree.set_focus_in(root, outline));
    tick(&mut ui);

    let before = AccessFrame::read(&ui);
    assert_eq!(before.node(outline).role(), Role::Tree);
    assert_eq!(
        before.node(outline).active_descendant(),
        Some(before.id(camera))
    );
    assert_eq!(before.node(camera).is_selected(), Some(true));
    assert_eq!(before.node(light).is_selected(), Some(true));
    assert!(ui.tree.set_accessibility_focus(root, camera));
    tick(&mut ui);
    let focused_background = ui.tree.style(camera).unwrap().background;
    let focused_header = ui.tree.style(header).unwrap().border_color;
    assert_eq!(ui.tree.focused(), Some(camera));

    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: PEER,
    });
    tick(&mut ui);
    assert_eq!(ui.tree.focused_for_seat(PEER), Some(outside_b));
    assert_eq!(ui.tree.focused(), Some(camera));
    assert_eq!(
        ui.tree.style(camera).unwrap().background,
        focused_background
    );

    assert!(ui.tree.set_focus_in(root, outside_a));
    tick(&mut ui);
    assert_eq!(ui.tree.state_attr(header, "data-visual-focus-within"), None);
    assert_ne!(ui.tree.style(header).unwrap().border_color, focused_header);
    assert_ne!(
        ui.tree.style(camera).unwrap().background,
        focused_background
    );
    assert_eq!(ui.tree.state_attr(camera, "data-active"), Some("true"));
    let after = AccessFrame::read(&ui);
    assert_eq!(after.update.focus, after.id(outside_a));
    assert_eq!(after.node(camera).is_selected(), Some(true));
    assert_eq!(after.node(light).is_selected(), Some(true));
    assert_eq!(ui.tree.focused_for_seat(PEER), Some(outside_b));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn outliner_inline_rename_cancels_then_requests_the_same_key_and_accepts_host_readback() {
    let (mut ui, control) = outliner(&["camera"]);
    let outline = keyed(&ui, "outline");
    let original = row(&ui, control, "camera");
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, outline));
    press(&mut ui, KeyCode::Home);
    press(&mut ui, KeyCode::Function(2));
    let editor = ui.tree.focused().expect("inline editor focus");
    assert_ne!(editor, outline);
    assert_eq!(ui.tree.state_attr(original, "data-editing"), Some("true"));
    assert_eq!(AccessFrame::read(&ui).node(editor).role(), Role::TextInput);
    replace_text(&mut ui, editor, "Discarded");
    press(&mut ui, KeyCode::Escape);
    assert_eq!(ui.tree.focused(), Some(outline));
    assert_eq!(ui.tree.state_attr(original, "data-editing"), None);
    assert!(ui.take_output().actions.is_empty());
    assert_eq!(
        AccessFrame::read(&ui).node(original).label(),
        Some("Camera")
    );

    press(&mut ui, KeyCode::Function(2));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Camera");
    replace_text(&mut ui, editor, "Main camera");
    press(&mut ui, KeyCode::Enter);
    let actions = ui.take_output().actions;
    let [
        UiAction::Trigger {
            action,
            payload: Some(UiValue::Object(fields)),
            seat,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one rename intent, got {actions:?}");
    };
    assert_eq!(
        ui.store.action_interner().resolve(*action),
        Some("studio.rename-object")
    );
    assert_eq!(*seat, SeatId::PRIMARY);
    assert_eq!(fields["key"].as_str(), Some("camera"));
    assert_eq!(fields["label"].as_str(), Some("Main camera"));
    assert_eq!(ui.tree.focused(), Some(outline));
    assert_eq!(
        AccessFrame::read(&ui).node(original).label(),
        Some("Camera")
    );

    ui.base
        .set_tree_view_rows(
            &mut ui.tree,
            &mut ui.store,
            control,
            outliner_rows("Main camera"),
        )
        .unwrap();
    tick(&mut ui);
    let access = AccessFrame::read(&ui);
    assert_eq!(row(&ui, control, "camera"), original);
    assert_eq!(access.node(original).label(), Some("Main camera"));
    assert_eq!(
        access.node(outline).active_descendant(),
        Some(access.id(original))
    );
}

#[test]
fn outliner_drop_zones_publish_before_inside_after_and_reject_a_descendant_cycle() {
    let (mut ui, control) = outliner(&[]);
    let source = row(&ui, control, "camera");
    let descendant = center(&ui, row(&ui, control, "lens"));
    let target = row(&ui, control, "world");
    let start = center(&ui, source);
    let target_rect = ui.tree.visual_bounds(target).unwrap();
    let mut previous = descendant;
    down(&mut ui, start);
    move_to(&mut ui, start, descendant);
    tick(&mut ui);
    assert!(ui.tree.drag_session().is_some());
    assert_eq!(ui.tree.drag_over(), None);

    for (fraction, zone, attr) in [
        (0.1, DropZone::Before, "before"),
        (0.5, DropZone::Inside, "inside"),
        (0.9, DropZone::After, "after"),
    ] {
        let point = [start[0], target_rect.y + target_rect.height * fraction];
        move_to(&mut ui, previous, point);
        tick(&mut ui);
        assert_eq!(ui.tree.drag_over(), Some((target, zone)));
        assert_eq!(ui.tree.state_attr(target, "data-drop-zone"), Some(attr));
        previous = point;
    }
    up(&mut ui, previous);
    tick(&mut ui);
    let accepted = ui.take_output().actions;
    assert_eq!(
        accepted
            .iter()
            .filter(|action| matches!(action,
        UiAction::DragDrop { source: Some(from), target: to, zone: DropZone::After, .. }
        if (*from, *to) == (source, target)))
            .count(),
        1,
        "{accepted:?}"
    );
    assert_eq!(
        accepted
            .iter()
            .filter(|action| matches!(action,
        UiAction::Trigger { action, payload: Some(UiValue::Object(fields)), .. }
        if ui.store.action_interner().resolve(*action) == Some("studio.move-objects")
            && fields["target"].as_str() == Some("world")
            && fields["zone"].as_str() == Some("after")
            && fields["sources"].as_list() == Some(&[UiValue::from("camera")][..])))
            .count(),
        1,
        "{accepted:?}"
    );
    assert_eq!(ui.tree.state_attr(target, "data-drop-zone"), None);

    down(&mut ui, start);
    move_to(&mut ui, start, descendant);
    assert!(ui.tree.drag_session().is_some());
    up(&mut ui, descendant);
    tick(&mut ui);
    let vetoed = ui.take_output().actions;
    assert_eq!(
        vetoed
            .iter()
            .filter(|action| matches!(action,
        UiAction::DragCancel { source: from, .. } if *from == source))
            .count(),
        1,
        "{vetoed:?}"
    );
    assert!(
        !vetoed
            .iter()
            .any(|action| matches!(action, UiAction::DragDrop { .. } | UiAction::Trigger { .. }))
    );
    assert!(ui.tree.drag_session().is_none());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_retained_topology(&ui.tree);
}

fn assets() -> FretTester {
    mount(
        r#"
        import "@fret-ui/studio/components/asset_grid.fret"
        extern readonly rejected: Bool
        state selected: Value = "atlas"
        "#,
        r#"
        AssetGrid(virtualized: true, selection <=> selected, view_height: 112, content_height: 96) {
            row {
                gap: 8px
                AssetTile(label: "Atlas", asset_key: "atlas", draggable: true,
                    drag_kind: 17, drag_handle: 1) { root { width: 100px; height: 80px } }
                AssetTile(label: "River", asset_key: "river", drop_rejected: rejected) {
                    root { width: 100px; height: 80px }
                }
                AssetTile(label: "Forest", asset_key: "forest") {
                    root { width: 100px; height: 80px }
                }
            }
        }
        button("Outside") { key: "outside"; width: 100px; height: 32px }
        "#,
        &[("rejected", false.into())],
    )
}

#[test]
fn asset_grid_logical_active_has_its_own_inset_and_one_tab_stop() {
    let mut ui = assets();
    let list = keyed(&ui, "assets-listbox");
    let [atlas, river] =
        ["Atlas", "River"].map(|label| labelled_role(&ui, label, Some(SemanticsRole::Option)));
    press(&mut ui, KeyCode::Tab);
    press(&mut ui, KeyCode::Home);
    assert_eq!(ui.tree.focused(), Some(list));
    assert_eq!(ui.tree.state_attr(atlas, "data-active"), Some("true"));
    assert!(
        !ui.tree
            .pseudo_state(atlas)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    let access = AccessFrame::read(&ui);
    assert_eq!(
        access.node(list).active_descendant(),
        Some(access.id(atlas))
    );
    assert_eq!(access.node(atlas).is_selected(), Some(true));
    let inset = ui
        .tree
        .style(atlas)
        .unwrap()
        .decoration
        .unwrap()
        .shadows
        .into_iter()
        .find(|shadow| shadow.inset)
        .expect("logical active inset");
    assert_eq!(inset.spread, 1.0);

    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let access = AccessFrame::read(&ui);
    assert_eq!(
        access.node(list).active_descendant(),
        Some(access.id(river))
    );
    assert_eq!(access.node(atlas).is_selected(), Some(true));
    assert_eq!(access.node(river).is_selected(), Some(false));
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(keyed(&ui, "outside")));
}

#[test]
fn asset_grid_lift_rejection_and_drop_target_stay_distinct_until_cancel() {
    let mut ui = assets();
    let [atlas, river, forest] = ["Atlas", "River", "Forest"]
        .map(|label| labelled_role(&ui, label, Some(SemanticsRole::Option)));
    ui.tree
        .set_drop_target(forest, Some(DropTarget::new(DragKindId(17))));
    let [start, rejected, target] = [atlas, river, forest].map(|node| center(&ui, node));
    let rejected_path = ui.store.path("rejected");
    let border = |ui: &FretTester, node| {
        ui.tree
            .style(node)
            .unwrap()
            .decoration
            .map_or(BorderStyle::Solid, |style| style.border_style)
    };

    down(&mut ui, start);
    move_to(&mut ui, start, rejected);
    assert!(ui.store.set(rejected_path, true.into()));
    tick(&mut ui);
    assert!(ui.tree.drag_session().is_some());
    assert_eq!(ui.tree.drag_over(), None);
    assert_eq!(border(&ui, atlas), BorderStyle::Dashed);
    assert_eq!(border(&ui, river), BorderStyle::Dashed);
    assert_ne!(
        ui.tree.style(atlas).unwrap().border_color,
        ui.tree.style(river).unwrap().border_color
    );
    let rejected_surface = ui.tree.style(river).unwrap().background;

    move_to(&mut ui, rejected, target);
    assert!(ui.store.set(rejected_path, false.into()));
    ui.pump(Duration::from_millis(96)).unwrap();
    assert_eq!(ui.tree.drag_over(), Some((forest, DropZone::Inside)));
    assert!(
        ui.tree
            .pseudo_state(forest)
            .contains(PseudoState::DRAG_OVER)
    );
    assert_eq!(border(&ui, river), BorderStyle::Solid);
    assert_ne!(ui.tree.style(forest).unwrap().background, rejected_surface);

    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    tick(&mut ui);
    assert_eq!(border(&ui, atlas), BorderStyle::Solid);
    assert!(
        !ui.tree
            .pseudo_state(forest)
            .contains(PseudoState::DRAG_OVER)
    );
    assert!(ui.tree.drag_session().is_none());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    let actions = ui.take_output().actions;
    assert_eq!(
        actions
            .iter()
            .filter(|action| matches!(action,
        UiAction::DragCancel { source, .. } if *source == atlas))
            .count(),
        1,
        "{actions:?}"
    );
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, UiAction::DragDrop { .. }))
    );
}

#[test]
fn virtual_outliner_shift_page_down_reveals_a_previously_unmounted_row() {
    use fret_core::{KeyStroke, Modifiers};

    let mut ui = mount(
        r#"import "@fret-ui/studio/components/tree_outliner.fret"
        state picked: List<RowKey> = ["row-00"]"#,
        "TreeOutliner(selection <=> picked, view_height: 96)",
        &[],
    );
    let control = ui.base.control(keyed(&ui, "outline")).unwrap();
    ui.with_mount(|tree, store, base, mount| {
        base.set_tree_view_skin(
            tree,
            store,
            mount,
            control,
            TreeViewSkin::new(Arc::clone(mount.module()), "TreeOutlinerRow", 8).with_overscan(0),
        )
        .unwrap();
    })
    .unwrap();
    let outline = keyed(&ui, "outline");
    let surface = ui.root();
    let key = |index| format!("row-{index:02}");
    ui.base
        .set_tree_view_rows(
            &mut ui.tree,
            &mut ui.store,
            control,
            (0..60).map(|index| TreeRow::new(key(index), key(index))),
        )
        .unwrap();
    tick(&mut ui);
    assert!(ui.tree.set_focus_in(surface, outline));
    press(&mut ui, KeyCode::Home);
    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
    let model = ui.base.tree_view(control).unwrap();
    let mounted_before: Vec<_> = (0..60)
        .filter(|&index| model.row_node(&key(index)).is_some())
        .collect();
    assert!(mounted_before.len() < 60);
    let stroke = KeyStroke::logical(
        KeyCode::PageDown,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    let mut active = ui
        .tree
        .semantic_node(outline)
        .unwrap()
        .active_descendant
        .and_then(|node| ui.tree.occupant_id(node));
    for _ in 0..8 {
        assert!(
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
        );
        ui.dispatch(InputEvent::KeyUp {
            stroke: stroke.clone(),
        });
        tick(&mut ui);
        tick(&mut ui);
        let next = ui
            .tree
            .semantic_node(outline)
            .unwrap()
            .active_descendant
            .and_then(|node| ui.tree.occupant_id(node));
        assert_ne!(active, next);
        active = next;
        if !mounted_before.iter().any(|&index| {
            ui.base
                .tree_view(control)
                .unwrap()
                .row_node(&key(index))
                .and_then(|node| ui.tree.occupant_id(node))
                == active
        }) {
            break;
        }
    }
    let semantic = ui.tree.semantic_node(outline).unwrap();
    let target = semantic.active_descendant.unwrap();
    let model = ui.base.tree_view(control).unwrap();
    let index = (0..60)
        .find(|&index| model.row_node(&key(index)) == Some(target))
        .unwrap();
    assert!(!mounted_before.contains(&index));
    let native = AccessFrame::read(&ui);
    assert_eq!(
        native.node(outline).active_descendant(),
        Some(native.id(target))
    );
    assert_eq!(ui.tree.focused(), Some(outline));
}
