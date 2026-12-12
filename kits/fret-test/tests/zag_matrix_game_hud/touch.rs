use fret_a11y::accesskit::{Action, Role};
use fret_core::{
    GestureAdmissionError, GestureCollector, InputDeviceId, InputResponse, OwnerStamp, PseudoState,
    SequencePhase,
    input::{GestureCollection, PointerDispatchOptions},
    semantics::SemanticsRole,
};
use fret_game::touch::VirtualStick;
use fret_render::BorderStyle;
use fret_test::assert_retained_topology;

use crate::package_fixtures::part;

use super::{
    AccessKitFrame, DOWN, FretTester, InputEvent, P2, PointerId, PointerPhase, UP, center,
    labelled_role, mount, present, set, silent, store, take_trigger,
};

const DEVICE: InputDeviceId = InputDeviceId(17);
const STICK: PointerId = PointerId::Touch(1);
const ACTION: PointerId = PointerId::Touch(2);
const OTHER: PointerId = PointerId::Touch(3);

fn touch<'a>(
    ui: &mut FretTester,
    event: InputEvent,
    collect: Option<&'a mut GestureCollection<'a>>,
) -> InputResponse {
    let root = ui.root();
    let snapshot = ui
        .base
        .capture_input_for_device(&ui.tree, &event, Default::default(), DEVICE);
    let mut response = ui.tree.dispatch_with_pointer_options(
        root,
        event.clone(),
        Default::default(),
        PointerDispatchOptions {
            device: Some(DEVICE),
            collect_gestures: collect,
        },
    );
    ui.base.route_input(
        &mut ui.tree,
        &mut ui.store,
        root,
        &event,
        snapshot,
        &mut response,
    );
    response
}

fn cancel_touch(ui: &mut FretTester, id: PointerId) {
    touch(ui, InputEvent::PointerCancel { id }, None);
    assert!(ui.tree.pointer_capture_for_device(DEVICE, id).is_none());
}

fn publish_stick(ui: &mut FretTester, stick: &VirtualStick) {
    for (name, value) in [
        ("stick_x", f64::from(stick.movement()[0]).into()),
        ("held", stick.active_pointer().is_some().into()),
        ("sprinting", stick.sprinting().into()),
    ] {
        let path = ui.store.path(name);
        if ui.store.get(path) != Some(&value) {
            set(ui, name, value);
        }
    }
    present(ui);
}

#[test]
fn touch_controls_keep_one_stick_owner_and_clear_held_feedback_on_device_retirement() {
    let mut ui = mount(
        r#"@fret(1)

import { TouchControls } from "@fret_ui/hud_recipes/touch_controls.fret"

extern stick_x: Number

extern held: Bool

extern sprinting: Bool

extern locked: Bool

action used(RowKey)

export component Scene() {
    TouchControls(
        stick_x: stick_x,
        stick_held: held,
        sprinting: sprinting,
        actions: [
        { id: 1u64, label: "Jump", disabled: locked },
        { id: 2u64, label: "Cast", disabled: true },
    ],
    ) {
        on activate(id) => emit used(id)
    }
}
"#,
        store([
            ("stick_x", 0.0.into()),
            ("held", false.into()),
            ("sprinting", false.into()),
            ("locked", false.into()),
        ]),
        (500.0, 280.0),
        Default::default(),
    );
    ui.tree.set_pointer_device_seat(DEVICE, P2);
    let stick_node = part(&ui, "stick");
    let thumb = part(&ui, "thumb");
    let jump = labelled_role(&ui, "Jump", SemanticsRole::Button);
    let cast = labelled_role(&ui, "Cast", SemanticsRole::Button);
    let [start, jump_point, cast_point, neutral] =
        [stick_node, jump, cast, thumb].map(|node| center(&ui, node));
    let native = AccessKitFrame::new(&ui);
    assert_eq!(native.node(stick_node).role(), Role::Group);
    assert!(native.node(cast).is_disabled());
    assert!(!native.node(cast).supports_action(Action::Click));
    assert_eq!(
        ui.tree
            .style(cast)
            .unwrap()
            .decoration
            .unwrap()
            .border_style,
        BorderStyle::Dashed
    );
    let resting = ui.tree.style(thumb).unwrap().background;
    let owner = OwnerStamp {
        node: stick_node,
        occupant: ui.tree.occupant_epoch(stick_node).unwrap(),
        registration_gen: 0,
    };
    let mut stick = VirtualStick::new(52.0, 0.1, 0.8).unwrap();
    let mut gesture = None;
    let mut on_press = |press: &mut GestureCollector<'_>| {
        assert_eq!(press.target(), stick_node);
        stick.register_candidate(press, owner, 1).unwrap();
        gesture = Some(press.gesture());
    };
    touch(&mut ui, DOWN.at(STICK, start), Some(&mut on_press));
    let gesture = gesture.unwrap();
    let begin = ui.tree.gesture_arena().last_sample(gesture).unwrap();
    assert!(stick.handle_gesture(STICK, begin, start));
    publish_stick(&mut ui, &stick);
    assert_ne!(ui.tree.style(thumb).unwrap().background, resting);
    assert_eq!(center(&ui, thumb), neutral);

    let mut compete = |press: &mut GestureCollector<'_>| {
        assert_eq!(press.target(), stick_node);
        assert!(matches!(
            stick.register_candidate(press, owner, 1),
            Err(GestureAdmissionError::Unavailable)
        ));
    };
    touch(&mut ui, DOWN.at(OTHER, start), Some(&mut compete));
    cancel_touch(&mut ui, OTHER);
    assert_eq!(stick.active_pointer(), Some(STICK));
    let right = [start[0] + 60.0, start[1]];
    touch(
        &mut ui,
        PointerPhase::Move([60.0, 0.0]).at(STICK, right),
        None,
    );
    let drag = ui.tree.gesture_arena().last_sample(gesture).unwrap();
    assert!(stick.handle_gesture(STICK, drag, right));
    assert_eq!(stick.movement(), [1.0, 0.0]);
    assert!(stick.sprinting());
    publish_stick(&mut ui, &stick);
    assert!(center(&ui, thumb)[0] > neutral[0] + 16.0);

    touch(&mut ui, DOWN.at(ACTION, jump_point), None);
    assert!(ui.tree.pseudo_state(jump).contains(PseudoState::ACTIVE));
    silent(&mut ui);
    touch(&mut ui, UP.at(ACTION, jump_point), None);
    take_trigger(&mut ui, "used", P2, Some(1_u64.into()));
    touch(&mut ui, DOWN.at(OTHER, cast_point), None);
    touch(&mut ui, UP.at(OTHER, cast_point), None);
    silent(&mut ui);
    assert_eq!(stick.active_pointer(), Some(STICK));

    touch(&mut ui, DOWN.at(ACTION, jump_point), None);
    set(&mut ui, "locked", true);
    present(&mut ui);
    assert!(AccessKitFrame::new(&ui).node(jump).is_disabled());
    let seat = ui.tree.seat_stamp(P2);
    cancel_touch(&mut ui, ACTION);
    cancel_touch(&mut ui, STICK);
    assert_eq!(
        ui.tree.gesture_arena().sequence(gesture).unwrap().phase,
        SequencePhase::Cancelled
    );
    assert!(stick.cancel(STICK));
    ui.tree.retire_input_seat(P2);
    assert!(!ui.tree.is_seat_stamp_live(seat));
    assert!(ui.tree.focused_for_seat(P2).is_none());
    set(&mut ui, "locked", false);
    publish_stick(&mut ui, &stick);
    ui.tree.set_pointer_device_seat(DEVICE, P2);
    touch(&mut ui, UP.at(ACTION, jump_point), None);
    silent(&mut ui);
    assert_eq!(center(&ui, thumb), neutral);
    assert_eq!(ui.tree.style(thumb).unwrap().background, resting);
    assert!(!ui.tree.pseudo_state(jump).contains(PseudoState::ACTIVE));
    assert_retained_topology(&ui.tree);
}
