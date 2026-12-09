use fret_base::{ControlId, WriteOutcome};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputDeviceId, InputEvent, NodeId, PointerButton,
    PointerId, PseudoState, SeatId, UiAction, input::PointerPhase,
};
use fret_data::{DataStore, UiValue};

use super::{
    FretTester, Observations,
    fixture::{dispatch_device, finish_actor, mount_actor, node, point},
    runner::{FrameAudit, STORM_STEP},
};

const SOURCE: &str = r#"@fret(1)
extern choice: String?
extern binding: String
action picked(RowKey)
action moved(Object)
action pickup_cancelled(RowKey)
action capture_cancelled()
template Scene {
    col {
        slot_transfer {
            key: "bag"
            on pickup(key) => emit picked(key)
            on transfer(request) => emit moved(request)
            on cancel(key) => emit pickup_cancelled(key)
            row {
                box @part(slot) { key: "sword"; item-key: "sword"; width: 60px; height: 40px }
                box @part(slot) { key: "shield"; item-key: "shield"; width: 60px; height: 40px }
            }
        }
        radial_menu {
            key: "wheel"; width: 160px; height: 160px; deadzone: 20
            value <=> choice
            box @part(item) { key: "east"; item-key: "east"; width: 24px; height: 24px }
            box @part(item) { key: "south"; item-key: "south"; width: 24px; height: 24px }
            box @part(item) { key: "west"; item-key: "west"; width: 24px; height: 24px }
            box @part(item) { key: "north"; item-key: "north"; width: 24px; height: 24px }
        }
        input_capture {
            key: "capture"; value <=> binding
            on cancel => emit capture_cancelled()
            button @part(trigger) { key: "arm"; width: 96px; height: 30px }
        }
    }
}
"#;

const SECONDARY: SeatId = SeatId(2);
const SLOT_MOUSE: InputDeviceId = InputDeviceId(41);
const WHEEL_MOUSE: InputDeviceId = InputDeviceId(42);
const MOUSE: PointerId = PointerId::Mouse;
const DOWN: PointerPhase = PointerPhase::Down(PointerButton::Primary);
const UP: PointerPhase = PointerPhase::Up(PointerButton::Primary);

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("game seat fixture");
    let mut store = DataStore::new();
    let choice = store.path("choice");
    let binding = store.path("binding");
    let _ = store.set(choice, UiValue::Null);
    assert!(store.set(binding, "Key(E)".into()));
    let mut ui = mount_actor(SOURCE, (260.0, 260.0), store);
    let retire_wheel = mode & 1 != 0;
    let (slot_seat, wheel_seat, peer_mouse) = if retire_wheel {
        (SeatId::PRIMARY, SECONDARY, WHEEL_MOUSE)
    } else {
        (SECONDARY, SeatId::PRIMARY, SLOT_MOUSE)
    };
    ui.tree.set_pointer_device_seat(SLOT_MOUSE, slot_seat);
    ui.tree.set_pointer_device_seat(WHEEL_MOUSE, wheel_seat);
    frames.present(&mut ui, STORM_STEP, "game seat mounted");

    let bag = ui.base.control(node(&ui, "bag")).unwrap();
    let wheel = node(&ui, "wheel");
    let radial = ui.base.control(wheel).unwrap();
    let capture = ui.base.control(node(&ui, "capture")).unwrap();
    let arm = node(&ui, "arm");
    let root = ui.root();
    let [from, to] = if mode & 2 == 0 {
        ["sword", "shield"]
    } else {
        ["shield", "sword"]
    };
    let start = point(&ui, node(&ui, from));
    let dest = point(&ui, node(&ui, to));
    let center = point(&ui, wheel);
    let (sector, dx) = if mode & 4 == 0 {
        ("east", 55.0)
    } else {
        ("west", -55.0)
    };
    let aim = [center[0] + dx, center[1]];
    let aimed_at = node(&ui, sector);

    assert!(dispatch_device(&mut ui, SLOT_MOUSE, DOWN.at(MOUSE, start)).consumed);
    frames.present(&mut ui, STORM_STEP, "slot pickup");
    assert_eq!(trigger(&mut ui, "picked", slot_seat).as_str(), Some(from));
    assert_pick(&ui, bag, from, to, false);

    assert!(dispatch_device(&mut ui, WHEEL_MOUSE, DOWN.at(MOUSE, center)).consumed);
    frames.present(&mut ui, STORM_STEP, "radial capture alongside slot pickup");
    dispatch_device(
        &mut ui,
        WHEEL_MOUSE,
        PointerPhase::Move([dx, 0.0]).at(MOUSE, aim),
    );
    frames.present(&mut ui, STORM_STEP, "radial aim");
    let token = ui
        .tree
        .controller_capture_token_for_device(WHEEL_MOUSE, MOUSE)
        .expect("radial capture token");
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(WHEEL_MOUSE, MOUSE)
            .unwrap()
            .target,
        wheel
    );
    assert!(
        ui.tree
            .pseudo_state(aimed_at)
            .contains(PseudoState::SELECTED)
    );

    dispatch_device(
        &mut ui,
        SLOT_MOUSE,
        PointerPhase::Move([dest[0] - start[0], 0.0]).at(MOUSE, dest),
    );
    frames.present(&mut ui, STORM_STEP, "parallel mouse motion");
    assert_pick(&ui, bag, from, to, true);
    assert_eq!(
        ui.tree
            .controller_capture_token_for_device(WHEEL_MOUSE, MOUSE),
        Some(token)
    );
    assert!(
        ui.tree
            .pseudo_state(aimed_at)
            .contains(PseudoState::SELECTED)
    );
    assert!(ui.take_output().actions.is_empty());

    let primary_focus = ui.tree.focused();
    let stamp = ui.tree.seat_stamp(SECONDARY);
    ui.tree.retire_input_seat(SECONDARY);
    assert!(!ui.tree.is_seat_stamp_live(stamp));
    assert_eq!(ui.tree.focused_for_seat(SECONDARY), None);
    ui.tree.set_pointer_device_seat(peer_mouse, SECONDARY);

    let stale_point = if retire_wheel { aim } else { dest };
    // Deliver the old release under the reused seat before delivering its remaining samples.
    for (index, event) in [
        UP.at(MOUSE, stale_point),
        PointerPhase::Move([2.0, 0.0]).at(MOUSE, stale_point),
        InputEvent::PointerCancel { id: MOUSE },
    ]
    .into_iter()
    .enumerate()
    {
        dispatch_device(&mut ui, peer_mouse, event);
        frames.present(&mut ui, STORM_STEP, "reused game seat stale pointer");
        assert_eq!(ui.tree.focused(), primary_focus);
        if retire_wheel {
            assert!(
                ui.tree
                    .pointer_capture_for_device(WHEEL_MOUSE, MOUSE)
                    .is_none()
            );
            assert!(
                !ui.tree
                    .pseudo_state(aimed_at)
                    .contains(PseudoState::SELECTED)
            );
            assert_pick(&ui, bag, from, to, true);
        } else {
            assert_eq!(ui.base.slot_transfer_picked_key(bag), None);
            assert_eq!(ui.tree.state_attr(node(&ui, to), "data-drop-target"), None);
            assert_eq!(
                ui.tree
                    .controller_capture_token_for_device(WHEEL_MOUSE, MOUSE),
                Some(token)
            );
            if index == 0 {
                assert_eq!(
                    trigger(&mut ui, "pickup_cancelled", slot_seat).as_str(),
                    Some(from)
                );
            }
        }
        assert!(
            ui.take_output().actions.is_empty(),
            "retired pointer dispatched a business action"
        );
        assert_eq!(ui.store.get(choice), Some(&UiValue::Null));
    }

    arm_capture(&mut ui, capture, arm);
    frames.present(&mut ui, STORM_STEP, "reused seat arms input capture");
    ui.tree.retire_input_seat(SECONDARY);
    ui.tree.set_pointer_device_seat(peer_mouse, SECONDARY);
    assert!(ui.tree.set_focus_for_seat(root, SECONDARY, arm));
    dispatch_device(&mut ui, peer_mouse, UP.at(MOUSE, start));
    frames.present(
        &mut ui,
        STORM_STEP,
        "stale release after capture retirement",
    );
    assert!(!ui.base.input_capture_is_armed(capture));
    assert_eq!(
        trigger(&mut ui, "capture_cancelled", SECONDARY),
        UiValue::Null
    );
    assert_eq!(
        ui.store.get(binding).and_then(UiValue::as_str),
        Some("Key(E)")
    );

    arm_capture(&mut ui, capture, arm);
    frames.present(
        &mut ui,
        STORM_STEP,
        "input capture and primary gesture overlap",
    );
    if retire_wheel {
        drop_slot(&mut ui, frames, slot_seat, dest, from, to);
    } else {
        dispatch_device(&mut ui, WHEEL_MOUSE, UP.at(MOUSE, aim));
        frames.present(
            &mut ui,
            STORM_STEP,
            "primary radial release while peer is armed",
        );
        accept_string(&mut ui, radial, wheel_seat, sector);
    }
    assert!(ui.base.input_capture_is_armed(capture));
    let arm_point = point(&ui, arm);
    assert!(
        dispatch_device(
            &mut ui,
            peer_mouse,
            PointerPhase::Down(PointerButton::Secondary).at(MOUSE, arm_point)
        )
        .consumed
    );
    dispatch_device(
        &mut ui,
        peer_mouse,
        PointerPhase::Up(PointerButton::Secondary).at(MOUSE, arm_point),
    );
    frames.present(&mut ui, STORM_STEP, "fresh input binding after seat reuse");
    accept_string(&mut ui, capture, SECONDARY, "Mouse(Secondary)");
    assert!(!ui.base.input_capture_is_armed(capture));

    if retire_wheel {
        dispatch_device(&mut ui, WHEEL_MOUSE, DOWN.at(MOUSE, aim));
        frames.present(&mut ui, STORM_STEP, "fresh radial press after seat reuse");
        assert_ne!(
            ui.tree
                .controller_capture_token_for_device(WHEEL_MOUSE, MOUSE)
                .expect("fresh radial capture"),
            token
        );
        dispatch_device(&mut ui, WHEEL_MOUSE, UP.at(MOUSE, aim));
        frames.present(&mut ui, STORM_STEP, "fresh radial release after seat reuse");
        accept_string(&mut ui, radial, wheel_seat, sector);
    } else {
        dispatch_device(&mut ui, SLOT_MOUSE, DOWN.at(MOUSE, start));
        frames.present(&mut ui, STORM_STEP, "fresh pickup after seat reuse");
        assert_eq!(trigger(&mut ui, "picked", slot_seat).as_str(), Some(from));
        drop_slot(&mut ui, frames, slot_seat, dest, from, to);
    }

    frames.present(&mut ui, STORM_STEP, "game seat settled");
    assert_eq!(ui.base.slot_transfer_picked_key(bag), None);
    assert_eq!(ui.tree.state_attr(node(&ui, from), "data-picked"), None);
    assert_eq!(ui.tree.state_attr(node(&ui, to), "data-drop-target"), None);
    assert_eq!(ui.store.get(choice).and_then(UiValue::as_str), Some(sector));
    assert_eq!(
        ui.store.get(binding).and_then(UiValue::as_str),
        Some("Mouse(Secondary)")
    );
    assert!(!ui.base.input_capture_is_armed(capture));
    assert!(ui.take_output().actions.is_empty());
    finish_actor(&mut ui, frames);
    observed.game_seat_retirements += 2;
    observed.game_slot_transfers += 1;
    observed.game_radial_selections += 1;
    observed.game_capture_bindings += 1;
}

fn assert_pick(ui: &FretTester, bag: ControlId, from: &str, to: &str, over: bool) {
    assert_eq!(ui.base.slot_transfer_picked_key(bag), Some(from));
    assert_eq!(
        ui.tree.state_attr(node(ui, from), "data-picked"),
        Some("true")
    );
    assert_eq!(
        ui.tree.state_attr(node(ui, to), "data-drop-target"),
        over.then_some("true")
    );
}

fn arm_capture(ui: &mut FretTester, capture: ControlId, target: NodeId) {
    let root = ui.root();
    assert!(ui.tree.set_focus_for_seat(root, SECONDARY, target));
    assert!(
        ui.dispatch_raw(InputEvent::Confirm {
            seat: SECONDARY,
            device: ActiveInputDevice::Gamepad
        })
        .consumed
    );
    assert!(ui.base.input_capture_is_armed(capture));
}

fn drop_slot(
    ui: &mut FretTester,
    frames: &mut FrameAudit<'_>,
    seat: SeatId,
    dest: [f32; 2],
    from: &str,
    to: &str,
) {
    assert!(dispatch_device(ui, SLOT_MOUSE, UP.at(MOUSE, dest)).consumed);
    frames.present(ui, STORM_STEP, "slot transfer settles");
    let payload = trigger(ui, "moved", seat);
    let fields = payload.as_object().expect("slot transfer payload");
    assert_eq!(fields["from"].as_str(), Some(from));
    assert_eq!(fields["to"].as_str(), Some(to));
}

fn trigger(ui: &mut FretTester, name: &str, seat: SeatId) -> UiValue {
    let actions = ui.take_output().actions;
    let [
        UiAction::Trigger {
            action,
            seat: origin,
            payload,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one {name} action, got {actions:?}");
    };
    assert_eq!(ui.store.action_interner().resolve(*action), Some(name));
    assert_eq!(*origin, seat);
    payload.clone().unwrap_or_default()
}

fn accept_string(ui: &mut FretTester, control: ControlId, seat: SeatId, expected: &str) {
    let actions = ui.take_output().actions;
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            mode: EditMode::Absolute(original),
            ..
        },
        action @ UiAction::SetPath {
            path,
            phase: EditPhase::Commit,
            seat: origin,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one complete edit for {expected:?}, got {actions:?}");
    };
    assert_eq!(ui.store.get(*path), Some(original));
    assert_eq!(*origin, seat);
    assert_eq!(value.as_str(), Some(expected));
    let edit = ui.base.edit_key_for_action(action).expect("pending write");
    assert_eq!(edit.control, control);
    let revision = ui.store.revision(*path).expect("bound path revision") + 1;
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: value.clone(),
            revision
        }
    ));
    assert!(ui.store.set(*path, value.clone()));
}
