#![forbid(unsafe_code)]

use fret_base::{BaseRuntime, ControlId};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputDeviceId, InputEvent, InputResponse,
    InputRoutePolicy, KeyCode, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction,
    UiTree,
    input::{GamepadAxis, PhysicalSequenceId, PointerSequenceKey},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const PLAYER: SeatId = SeatId(2);
const FIRST_MOUSE: InputDeviceId = InputDeviceId(41);
const SECOND_MOUSE: InputDeviceId = InputDeviceId(42);
const INVENTORY: &str = r#"@fret(1)
action picked(RowKey)
action moved(Object)
action cancelled(RowKey)
template Main {
    slot_transfer {
        key: "inventory"
        on pickup(key) => emit picked(key)
        on transfer(payload) => emit moved(payload)
        on cancel(key) => emit cancelled(key)
        row {
            box @part(slot) { key: "source"; item-key: "sword"; width: 80px; height: 32px }
            box @part(slot) { key: "destination"; item-key: "shield"; width: 80px; height: 32px }
        }
    }
}
"#;
const BINDING: &str = r#"@fret(1)
extern binding: String
action cancelled()
template Main {
    col {
        input_capture {
            key: "capture"
            value <=> binding
            on cancel => emit cancelled()
            button @part(trigger) { key: "trigger"; width: 100px; height: 32px }
        }
        button { key: "other"; width: 100px; height: 32px }
    }
}
"#;
const WHEEL: &str = r#"@fret(1)
action chose(String)
template Main {
    radial_menu {
        key: "wheel"
        width: 200px
        height: 200px
        value: ""
        on change(value) => {
            if (value != null) { emit chose(value ?? "") }
        }
        box @part(item) { key: "east"; item-key: "east"; width: 30px; height: 30px }
        box @part(item) { key: "west"; item-key: "west"; width: 30px; height: 30px }
    }
}
"#;

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        if source == BINDING {
            let path = store.path("binding");
            assert!(store.set(path, "Unset".into()));
        }
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
        base.sync_layout(&mut tree);
        tree.set_pointer_device_seat(FIRST_MOUSE, PLAYER);
        tree.set_pointer_device_seat(SECOND_MOUSE, PLAYER);
        Self {
            tree,
            store,
            base,
            mount,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn point(&self, key: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree
                .set_focus_for_seat(self.mount.root(), PLAYER, node)
        );
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn pointer(
        &mut self,
        device: InputDeviceId,
        sequence: Option<u64>,
        down: bool,
        key: &str,
    ) -> InputResponse {
        let point = self.point(key);
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let press = sequence.map(|sequence| PointerSequenceKey {
            device,
            pointer: id,
            button,
            sequence: PhysicalSequenceId(sequence),
        });
        let event = if down {
            InputEvent::PointerDown { id, button, point }
        } else {
            InputEvent::PointerUp { id, button, point }
        };
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
            (Some(device), press),
        )
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn assert_trigger(&mut self, name: &str, source: ChangeSource) {
        let actions = self.actions();
        assert!(
            matches!(
                actions.as_slice(),
                [UiAction::Trigger { action, seat: PLAYER, source_kind, .. }]
                    if self.store.action_interner().resolve(*action) == Some(name)
                        && *source_kind == source
            ),
            "{actions:?}"
        );
    }

    fn assert_binding(&mut self, binding: &str, source: ChangeSource) {
        let actions = self.actions();
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Commit, seat: PLAYER, source_kind,
                        mode: EditMode::Absolute(UiValue::Str(value)), ..
                    } if value.as_ref() == binding && *source_kind == source
                ))
                .count(),
            1,
            "{actions:?}"
        );
    }

    fn set_game_only(&mut self, enabled: bool) {
        let root = self.mount.root();
        assert!(
            self.tree
                .set_active_stack_scope(root, Some(InputRoutePolicy::UiThenEngine))
                .is_some()
        );
        assert!(self.tree.set_active_stack_policy_for_seat(
            root,
            PLAYER,
            enabled.then_some(InputRoutePolicy::EngineOnly),
        ));
    }
}

fn confirm() -> InputEvent {
    InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat: PLAYER,
    }
}

fn gamepad_button(button: KeyCode, pressed: bool, repeat: bool) -> InputEvent {
    InputEvent::GamepadButton {
        button,
        pressed,
        repeat,
        seat: PLAYER,
    }
}

fn trigger(value: f32) -> InputEvent {
    InputEvent::GamepadAxis {
        axis: GamepadAxis::R2,
        value,
        seat: PLAYER,
    }
}

fn aim_east() -> InputEvent {
    InputEvent::GamepadAxis {
        axis: GamepadAxis::RightStickX,
        value: 0.9,
        seat: PLAYER,
    }
}

#[test]
fn raw_south_picks_and_drops_for_the_routed_seat() {
    let mut scene = Scene::new(INVENTORY);
    let control = scene.control("inventory");
    scene.focus("source");
    assert!(
        scene
            .send(gamepad_button(KeyCode::GamepadSouth, true, false))
            .consumed
    );
    assert_eq!(scene.base.slot_transfer_picked_key(control), Some("sword"));
    scene.assert_trigger("picked", ChangeSource::Gamepad);

    scene.focus("destination");
    scene.send(gamepad_button(KeyCode::GamepadSouth, true, true));
    scene.send(gamepad_button(KeyCode::GamepadSouth, false, false));
    assert!(scene.actions().is_empty());
    assert_eq!(scene.base.slot_transfer_picked_key(control), Some("sword"));
    assert!(
        scene
            .send(gamepad_button(KeyCode::GamepadSouth, true, false))
            .consumed
    );
    assert_eq!(scene.base.slot_transfer_picked_key(control), None);
    scene.assert_trigger("moved", ChangeSource::Gamepad);
}

#[test]
fn raw_south_arms_capture_and_its_release_preserves_the_session() {
    let mut scene = Scene::new(BINDING);
    let control = scene.control("capture");
    scene.focus("trigger");
    assert!(
        scene
            .send(gamepad_button(KeyCode::GamepadSouth, true, false))
            .consumed
    );
    assert!(scene.base.input_capture_is_armed(control));
    assert!(
        scene
            .send(gamepad_button(KeyCode::GamepadSouth, false, false))
            .consumed
    );
    assert!(scene.base.input_capture_is_armed(control));
    assert!(scene.actions().is_empty());
    assert!(
        scene
            .send(gamepad_button(KeyCode::GamepadNorth, true, false))
            .consumed
    );
    assert!(!scene.base.input_capture_is_armed(control));
    scene.assert_binding("Gamepad(North)", ChangeSource::Gamepad);
}

#[test]
fn a_live_slot_drag_rejects_a_second_mouse_and_same_seat_confirm() {
    let mut scene = Scene::new(INVENTORY);
    let control = scene.control("inventory");
    assert!(scene.pointer(FIRST_MOUSE, Some(1), true, "source").consumed);
    scene.assert_trigger("picked", ChangeSource::Mouse);

    scene.pointer(SECOND_MOUSE, Some(2), true, "destination");
    scene.pointer(SECOND_MOUSE, Some(2), false, "destination");
    scene.focus("destination");
    scene.send(confirm());
    scene.send(gamepad_button(KeyCode::GamepadSouth, true, false));
    scene.pointer(FIRST_MOUSE, Some(3), false, "destination");
    assert_eq!(scene.base.slot_transfer_picked_key(control), Some("sword"));
    assert!(scene.actions().is_empty());

    assert!(
        scene
            .pointer(FIRST_MOUSE, Some(1), false, "destination")
            .consumed
    );
    assert_eq!(scene.base.slot_transfer_picked_key(control), None);
    scene.assert_trigger("moved", ChangeSource::Mouse);
}

#[test]
fn radial_trigger_keeps_subthreshold_drift_but_rejects_handoff_and_press() {
    for (delta, press, commits) in [(1.0, false, true), (24.0, false, false), (0.0, true, false)] {
        let mut scene = Scene::new(WHEEL);
        scene.focus("wheel");
        scene.send(confirm());
        scene.send(aim_east());
        scene.send(trigger(0.9));
        assert!(
            scene
                .tree
                .pseudo_state(scene.node("east"))
                .contains(PseudoState::SELECTED)
        );

        if press {
            scene.pointer(FIRST_MOUSE, None, true, "west");
        } else {
            let point = scene.point("wheel");
            scene.base.dispatch_for_pointer(
                &mut scene.tree,
                &mut scene.store,
                scene.mount.root(),
                InputEvent::PointerMove {
                    id: PointerId::Mouse,
                    point,
                    delta: [delta, 0.0],
                },
                Default::default(),
                (Some(FIRST_MOUSE), None),
            );
        }
        assert_eq!(
            scene.tree.active_input_device_for_seat(PLAYER) == ActiveInputDevice::Gamepad,
            commits
        );
        scene.send(trigger(0.0));
        if commits {
            scene.assert_trigger("chose", ChangeSource::Gamepad);
        } else {
            assert!(scene.actions().is_empty());
        }
    }
}

#[test]
fn engine_only_routing_revokes_radial_aim_and_held_trigger() {
    let mut scene = Scene::new(WHEEL);
    scene.focus("wheel");
    scene.send(aim_east());
    scene.send(trigger(0.9));
    let east = scene.node("east");
    assert!(
        scene
            .tree
            .pseudo_state(east)
            .contains(PseudoState::SELECTED)
    );
    scene.set_game_only(true);
    assert!(!scene.send(trigger(0.0)).consumed);
    assert!(
        !scene
            .tree
            .pseudo_state(east)
            .contains(PseudoState::SELECTED)
    );
    assert!(scene.actions().is_empty());

    scene.set_game_only(false);
    scene.send(aim_east());
    scene.send(trigger(0.9));
    scene.send(trigger(0.0));
    scene.assert_trigger("chose", ChangeSource::Gamepad);
}

#[test]
fn keybind_capture_requires_a_core_verified_pointer_activation() {
    let mut scene = Scene::new(BINDING);
    let control = scene.control("capture");
    scene.pointer(FIRST_MOUSE, None, false, "trigger");
    assert!(!scene.base.input_capture_is_armed(control));
    scene.pointer(FIRST_MOUSE, None, true, "other");
    scene.pointer(FIRST_MOUSE, None, false, "trigger");
    assert!(!scene.base.input_capture_is_armed(control));
    scene.pointer(FIRST_MOUSE, None, true, "trigger");
    assert!(scene.pointer(FIRST_MOUSE, None, false, "trigger").consumed);
    assert!(scene.base.input_capture_is_armed(control));
}

#[test]
fn keybind_capture_consumes_only_the_captured_mouse_release() {
    for sequence in [None, Some(1)] {
        let mut scene = Scene::new(BINDING);
        let control = scene.control("capture");
        scene.focus("trigger");
        scene.send(confirm());
        assert!(
            scene
                .pointer(FIRST_MOUSE, sequence, true, "trigger")
                .consumed
        );
        assert!(!scene.base.input_capture_is_armed(control));
        if sequence.is_some() {
            scene.pointer(FIRST_MOUSE, Some(2), false, "trigger");
        }
        scene.pointer(SECOND_MOUSE, sequence, false, "trigger");
        assert!(
            scene
                .pointer(FIRST_MOUSE, sequence, false, "trigger")
                .consumed
        );
        assert!(!scene.base.input_capture_is_armed(control));
        scene.assert_binding("Mouse(Primary)", ChangeSource::Mouse);
    }
}

#[test]
fn engine_only_routing_revokes_capture_and_passes_the_binding_input() {
    let mut scene = Scene::new(BINDING);
    let control = scene.control("capture");
    scene.focus("trigger");
    scene.send(confirm());
    assert!(scene.base.input_capture_is_armed(control));
    scene.set_game_only(true);
    assert!(
        !scene
            .send(gamepad_button(KeyCode::GamepadNorth, true, false))
            .consumed
    );
    assert!(!scene.base.input_capture_is_armed(control));
    scene.assert_trigger("cancelled", ChangeSource::Programmatic);
}
