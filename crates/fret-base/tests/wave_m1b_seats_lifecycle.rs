#![forbid(unsafe_code)]

use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, RowKey, TreeRow};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputDeviceId, InputEvent, InputResponse,
    KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountDelta, MountedBlueprint},
};

const SECONDARY: SeatId = SeatId(2);
const MOUSE_A: InputDeviceId = InputDeviceId(10);
const MOUSE_B: InputDeviceId = InputDeviceId(11);

struct Ui {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
}

impl Ui {
    fn mount(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in values {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut ui = Self {
            tree,
            store,
            runtime,
            mount,
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([300.0, 200.0])));
        self.runtime.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.runtime.control(self.node(key)).unwrap()
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    }

    fn focus(&mut self, seat: SeatId, node: NodeId) {
        assert!(self.tree.set_focus_for_seat(self.mount.root(), seat, node));
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn pointer(&mut self, device: InputDeviceId, event: InputEvent) -> InputResponse {
        self.runtime.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
            (Some(device), None),
        )
    }

    fn advance(&mut self, ms: u64) {
        let frame = self.runtime.frame_counter() + 1;
        self.runtime.advance(
            &mut self.tree,
            &mut self.store,
            frame,
            Duration::from_millis(ms),
        );
    }

    fn flush(&mut self) {
        self.runtime
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn assert_trigger(&self, action: &UiAction, name: &str, seat: SeatId) -> Option<UiValue> {
        let UiAction::Trigger {
            action: action_id,
            seat: owner,
            payload,
            ..
        } = action
        else {
            panic!("expected {name}, got {action:?}");
        };
        assert_eq!(self.store.action_interner().resolve(*action_id), Some(name));
        assert_eq!(*owner, seat, "{action:?}");
        payload.clone()
    }
}

fn down(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerDown {
        id,
        button: PointerButton::Primary,
        point,
    }
}

fn up(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerUp {
        id,
        button: PointerButton::Primary,
        point,
    }
}

fn motion(id: PointerId, from: [f32; 2], point: [f32; 2]) -> InputEvent {
    InputEvent::PointerMove {
        id,
        point,
        delta: [point[0] - from[0], point[1] - from[1]],
    }
}

fn key_down(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

fn confirm(seat: SeatId) -> InputEvent {
    InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    }
}

fn cancel(seat: SeatId) -> InputEvent {
    InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat,
    }
}

#[test]
fn slider_drag_keeps_the_physical_pointer_seat_through_commit() {
    let source = r#"@fret(1)
    extern position: Number
    template Main {
        col {
            button { key: "primary"; width: 70px; height: 24px }
            slider {
                key: "slider"
                value <=> position
                min: 0; max: 100; step: 1
                width: 200px; height: 32px
                box @part(track) {
                    width: 200px; height: 32px
                    box @part(thumb) { key: "thumb"; width: 16px; height: 24px }
                }
            }
        }
    }
    "#;
    for pointer in [PointerId::Mouse, PointerId::Touch(1)] {
        let mut ui = Ui::mount(source, &[("position", UiValue::F64(25.0))]);
        ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
        let primary = ui.node("primary");
        let thumb = ui.node("thumb");
        ui.focus(SeatId::PRIMARY, primary);
        let from = ui.center(thumb);
        let to = [from[0] + 60.0, from[1]];
        ui.pointer(MOUSE_A, down(pointer, from));
        ui.pointer(MOUSE_A, motion(pointer, from, to));
        ui.pointer(MOUSE_A, up(pointer, to));

        let slider = ui.control("slider");
        let edit = ui.runtime.state(slider).unwrap().edit_key().unwrap();
        assert_eq!(edit.seat, SECONDARY, "{pointer:?}");
        assert_eq!(ui.tree.focused_for_seat(SECONDARY), Some(thumb));
        assert_eq!(ui.tree.focused_for_seat(SeatId::PRIMARY), Some(primary));
        let actions = ui.actions();
        assert!(
            matches!(actions.last(), Some(UiAction::SetPath {
            phase: EditPhase::Commit, seat, tx, mode: EditMode::Absolute(UiValue::F64(value)), ..
        }) if *seat == SECONDARY && tx.0 == edit.tx && *value > 25.0),
            "{actions:?}"
        );
    }
}

#[test]
fn hold_button_ignores_other_mouse_events_from_the_same_seat() {
    let source = r#"@fret(1)
    action held()
    template Main {
        hold_button {
            hold-ms: 80
            decay-rate: 1
            on press => emit held()
            box @part(trigger) { key: "trigger"; width: 100px; height: 40px }
        }
    }
    "#;
    let mouse = PointerId::Mouse;
    for foreign_event in ["release", "cancel", "leave", "move outside"] {
        let mut ui = Ui::mount(source, &[]);
        ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
        ui.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);
        let point = ui.center(ui.node("trigger"));
        ui.pointer(MOUSE_A, down(mouse, point));
        ui.advance(25);
        assert!(ui.actions().is_empty());
        ui.pointer(MOUSE_B, down(mouse, point));
        let event = match foreign_event {
            "release" => up(mouse, point),
            "cancel" => InputEvent::PointerCancel { id: mouse },
            "leave" => InputEvent::PointerLeave { id: mouse },
            _ => motion(mouse, point, [250.0, 160.0]),
        };
        ui.pointer(MOUSE_B, event);
        ui.advance(50);
        ui.advance(50);
        let actions = ui.actions();
        let [held] = actions.as_slice() else {
            panic!("mouse A should complete its hold after mouse B's {foreign_event}: {actions:?}");
        };
        ui.assert_trigger(held, "held", SECONDARY);
    }
}

fn swipe_tree() -> (Ui, [NodeId; 3]) {
    let source = r#"@fret(1)
    action toggled(Object)
    template Main {
        col {
            button { key: "primary"; width: 70px; height: 24px }
            tree_view {
                key: "tree"
                row-template: "Row"; row-height: 24; row-overscan: 0
                swipe-toggle: true
                width: 200px; height: 144px
                on toggle(request) => emit toggled(request)
                scroll_view {
                    width: 100%; height: 100%
                    scroll-axis: "vertical"
                    host_slot @part(content) { key: "content" }
                }
            }
        }
    }
    template Row {
        state row_key: RowKey = ""
        state label: String = ""
        box @part(item) {
            width: 200px; height: 24px
            box @part(toggle) { key: "toggle"; width: 28px; height: 24px }
        }
    }
    "#;
    let mut ui = Ui::mount(source, &[]);
    let id = ui.control("tree");
    let keys = ["first", "second", "third"];
    ui.runtime
        .set_tree_view_rows_by_key(
            &mut ui.tree,
            &mut ui.store,
            id,
            keys.map(|key| TreeRow::new_typed(RowKey::from(key), key)),
        )
        .unwrap();
    ui.layout();
    let view = ui.runtime.tree_view(id).unwrap();
    let toggles = keys.map(|key| {
        let row = view.row_node_by_key(&RowKey::from(key)).unwrap();
        ui.tree.find_by_key(row, "toggle").unwrap()
    });
    ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
    (ui, toggles)
}

#[test]
fn tree_swipe_attributes_the_first_and_crossed_row_to_the_pointer_seat() {
    let (mut ui, [first, second, _]) = swipe_tree();
    let mouse = PointerId::Mouse;
    let start = ui.center(first);
    let end = ui.center(second);
    ui.pointer(MOUSE_A, down(mouse, start));
    ui.pointer(MOUSE_A, motion(mouse, start, end));
    ui.pointer(MOUSE_A, up(mouse, end));

    let actions = ui.actions();
    assert_eq!(actions.len(), 2, "{actions:?}");
    for (action, key) in actions.iter().zip(["first", "second"]) {
        let Some(UiValue::Object(payload)) = ui.assert_trigger(action, "toggled", SECONDARY) else {
            panic!("expected toggle payload: {action:?}");
        };
        assert_eq!(payload["key"].as_str(), Some(key));
        assert_eq!(payload["checked"].as_bool(), Some(true));
    }
}

#[test]
fn tree_swipe_cancel_is_owned_by_the_swiping_seat() {
    let (mut ui, [first, second, third]) = swipe_tree();
    ui.focus(SeatId::PRIMARY, ui.node("primary"));
    let mouse = PointerId::Mouse;
    let [start, middle, end] = [first, second, third].map(|node| ui.center(node));
    ui.pointer(MOUSE_A, down(mouse, start));
    assert_eq!(ui.actions().len(), 1);

    for foreign_cancel in [cancel(SeatId::PRIMARY), key_down(KeyCode::Escape)] {
        ui.dispatch(foreign_cancel);
        assert_eq!(
            ui.tree
                .pointer_capture_for_device(MOUSE_A, mouse)
                .map(|capture| capture.target),
            Some(first),
        );
    }
    ui.pointer(MOUSE_A, motion(mouse, start, middle));
    assert_eq!(ui.actions().len(), 1);

    ui.dispatch(cancel(SECONDARY));
    assert!(ui.tree.pointer_capture_for_device(MOUSE_A, mouse).is_none());
    ui.pointer(MOUSE_A, motion(mouse, middle, end));
    ui.pointer(MOUSE_A, up(mouse, end));
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_swipe_retires_on_owner_cancel_or_surface_blur() {
    for terminal in [cancel(SECONDARY), InputEvent::WindowFocus(false)] {
        let (mut ui, [first, second, _]) = swipe_tree();
        let mouse = PointerId::Mouse;
        let [start, end] = [first, second].map(|node| ui.center(node));
        ui.pointer(MOUSE_A, down(mouse, start));
        assert_eq!(ui.actions().len(), 1);

        ui.dispatch(terminal);
        assert!(ui.tree.pointer_capture_for_device(MOUSE_A, mouse).is_none());
        if !ui.tree.window_has_focus(ui.mount.root()) {
            ui.dispatch(InputEvent::WindowFocus(true));
        }
        ui.pointer(MOUSE_A, motion(mouse, start, end));
        ui.pointer(MOUSE_A, up(mouse, end));
        assert!(ui.actions().is_empty());
    }
}

fn input_capture() -> Ui {
    Ui::mount(
        r#"@fret(1)
        extern binding: String
        action capture_cancelled()
        template Main {
            input_capture {
                key: "capture"
                value <=> binding
                on cancel => emit capture_cancelled()
                button @part(trigger) { key: "trigger"; width: 100px; height: 32px }
            }
        }
        "#,
        &[("binding", "Key(E)".into())],
    )
}

#[test]
fn input_capture_rearm_releases_the_previous_seats_keys() {
    let mut ui = input_capture();
    let trigger = ui.node("trigger");
    let id = ui.control("capture");
    for seat in [SeatId::PRIMARY, SECONDARY] {
        ui.focus(seat, trigger);
        assert!(ui.dispatch(confirm(seat)).consumed);
        assert!(ui.runtime.input_capture_is_armed(id));
    }

    assert!(
        !ui.dispatch(key_down(KeyCode::Character("x".into())))
            .consumed
    );
    assert!(ui.runtime.input_capture_is_armed(id));
    let actions = ui.actions();
    let [cancelled] = actions.as_slice() else {
        panic!("expected only the replaced capture's cancellation: {actions:?}");
    };
    ui.assert_trigger(cancelled, "capture_cancelled", SeatId::PRIMARY);

    assert!(
        ui.dispatch(InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Keyboard,
            seat: SECONDARY,
        })
        .consumed
    );
    assert!(!ui.runtime.input_capture_is_armed(id));
    let actions = ui.actions();
    assert!(
        matches!(actions.last(), Some(UiAction::SetPath {
        phase: EditPhase::Commit, seat, mode: EditMode::Absolute(UiValue::Str(binding)), ..
    }) if *seat == SECONDARY && binding.as_ref() == "Nav(Right)"),
        "{actions:?}"
    );
}

#[test]
fn input_capture_ignores_the_index_key_from_a_reset_session() {
    let mut ui = input_capture();
    let control = ui.node("capture");
    let id = ui.control("capture");
    let trigger = ui.node("trigger");
    ui.focus(SeatId::PRIMARY, trigger);
    assert!(ui.dispatch(confirm(SeatId::PRIMARY)).consumed);
    ui.runtime.reconcile(
        &mut ui.tree,
        &mut ui.store,
        &ui.mount,
        &MountDelta {
            sessions_reset: vec![control],
            ..MountDelta::default()
        },
    );
    assert!(!ui.runtime.input_capture_is_armed(id));

    ui.focus(SECONDARY, trigger);
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert!(
        !ui.dispatch(key_down(KeyCode::Character("x".into())))
            .consumed
    );
    assert!(ui.runtime.input_capture_is_armed(id));
    assert!(ui.actions().is_empty());

    assert!(ui.dispatch(cancel(SECONDARY)).consumed);
    assert!(!ui.runtime.input_capture_is_armed(id));
    let actions = ui.actions();
    let [cancelled] = actions.as_slice() else {
        panic!("expected only the new capture's cancellation: {actions:?}");
    };
    ui.assert_trigger(cancelled, "capture_cancelled", SECONDARY);
}

#[test]
fn slot_transfer_disabling_cancels_the_pickup_once() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        extern enabled: Bool
        action picked(RowKey)
        action transfer_cancelled(RowKey)
        template Main {
            slot_transfer {
                key: "inventory"
                enabled: enabled
                on pickup(key) => emit picked(key)
                on cancel(key) => emit transfer_cancelled(key)
                box @part(slot) { key: "slot"; item-key: "sword"; width: 50px; height: 50px }
            }
        }
        "#,
        &[("enabled", UiValue::Bool(true))],
    );
    let id = ui.control("inventory");
    ui.focus(SECONDARY, ui.node("slot"));
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), Some("sword"));
    let actions = ui.actions();
    let [picked] = actions.as_slice() else {
        panic!("expected one pickup: {actions:?}");
    };
    assert_eq!(
        ui.assert_trigger(picked, "picked", SECONDARY),
        Some("sword".into())
    );

    let enabled = ui.store.path("enabled");
    assert!(ui.store.set(enabled, UiValue::Bool(false)));
    ui.flush();
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), None);
    assert_eq!(
        ui.tree.state_attr(ui.node("inventory"), "data-state"),
        Some("idle")
    );
    let actions = ui.actions();
    let [
        cancelled @ UiAction::Trigger {
            source_kind: ChangeSource::Programmatic,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one cancellation from disabling the transfer: {actions:?}");
    };
    assert_eq!(
        ui.assert_trigger(cancelled, "transfer_cancelled", SECONDARY),
        Some("sword".into())
    );

    ui.flush();
    ui.advance(100);
    assert!(ui.actions().is_empty());
}

const TYPEWRITER: &str = r#"@fret(1)
extern reduced: Bool
action completed()
template Main {
    typewriter {
        key: "typewriter"
        text: "Hello"
        speed: 10
        reduced-motion: reduced
        on complete => emit completed()
        text("Hello") @part(text) { key: "text" }
    }
}
"#;

fn assert_typewriter_completed_once(ui: &mut Ui) {
    let id = ui.control("typewriter");
    assert_eq!(ui.runtime.typewriter_visible_chars(id), Some(5));
    let actions = ui.actions();
    let [completed] = actions.as_slice() else {
        panic!("expected one typewriter completion: {actions:?}");
    };
    ui.assert_trigger(completed, "completed", SeatId::PRIMARY);
    let reduced = ui.store.path("reduced");
    for next in [false, true] {
        assert!(ui.store.set(reduced, UiValue::Bool(next)));
        ui.flush();
    }
    ui.advance(1000);
    assert!(ui.actions().is_empty());
}

#[test]
fn typewriter_reduced_motion_binding_completes_a_partial_line_once() {
    let mut ui = Ui::mount(TYPEWRITER, &[("reduced", UiValue::Bool(false))]);
    ui.advance(100);
    let id = ui.control("typewriter");
    assert_eq!(ui.runtime.typewriter_visible_chars(id), Some(1));
    assert!(ui.actions().is_empty());

    let reduced = ui.store.path("reduced");
    assert!(ui.store.set(reduced, UiValue::Bool(true)));
    ui.flush();
    assert_typewriter_completed_once(&mut ui);
}

#[test]
fn typewriter_initial_reduced_motion_completes_a_nonempty_line_once() {
    let mut ui = Ui::mount(TYPEWRITER, &[("reduced", UiValue::Bool(true))]);
    assert_typewriter_completed_once(&mut ui);
}
