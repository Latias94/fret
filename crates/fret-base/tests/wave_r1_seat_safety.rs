#![forbid(unsafe_code)]

use fret_base::{BaseRuntime, ControlId, DraftPhase, WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputDeviceId, InputEvent, InputResponse,
    KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton, PointerId, SeatId,
    UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const SECONDARY: SeatId = SeatId(2);
const MOUSE_A: InputDeviceId = InputDeviceId(41);
const MOUSE_B: InputDeviceId = InputDeviceId(42);

struct Ui {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
}

impl Ui {
    fn mount(source: &str, init: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in init {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).expect("valid blueprint"),
                "Main",
                Default::default(),
            )
            .expect("mount");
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
            .layout(LayoutPass::new(ViewportMetrics::new([400.0, 240.0])));
        self.runtime.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), key)
            .unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.runtime
            .control(self.node(key))
            .unwrap_or_else(|| panic!("missing control {key}"))
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(node).expect("visual bounds");
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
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

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn trigger_name(&self, action: &UiAction) -> Option<(&str, SeatId)> {
        let UiAction::Trigger { action, seat, .. } = action else {
            return None;
        };
        Some((self.store.action_interner().resolve(*action)?, *seat))
    }
}

fn confirm(seat: SeatId) -> InputEvent {
    InputEvent::Confirm {
        seat,
        device: ActiveInputDevice::Gamepad,
    }
}

#[test]
fn explicit_seat_is_none_for_pointer_events_and_some_for_seat_events() {
    assert_eq!(
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        }
        .explicit_seat(),
        None
    );
    assert_eq!(
        InputEvent::Wheel {
            id: PointerId::Mouse,
            point: [10.0, 10.0],
            delta: [0.0, -12.0],
            modifiers: Modifiers::default(),
        }
        .explicit_seat(),
        None
    );
    assert_eq!(
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
            repeat: false,
        }
        .explicit_seat(),
        None
    );
    assert_eq!(confirm(SECONDARY).explicit_seat(), Some(SECONDARY));
    assert_eq!(
        InputEvent::Cancel {
            seat: SECONDARY,
            device: ActiveInputDevice::Gamepad,
        }
        .explicit_seat(),
        Some(SECONDARY)
    );
}

#[test]
fn rejected_draft_does_not_survive_seat_retirement_and_id_reuse() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        extern reading: Number
        template Main {
            drag_number {
                key: "num"
                value <=> reading
                min: 0; max: 100; step: 1
                text_input @part(input) { key: "editor"; width: 100px; height: 28px }
            }
        }
        "#,
        &[("reading", UiValue::F64(10.0))],
    );
    let editor = ui.node("editor");
    let id = ui.control("num");
    assert!(
        ui.tree
            .set_focus_for_seat(ui.mount.root(), SECONDARY, editor)
    );
    assert!(
        ui.dispatch(InputEvent::Navigate {
            seat: SECONDARY,
            direction: NavDirection::Up,
            device: ActiveInputDevice::Gamepad,
        })
        .consumed
    );
    let old_key = ui
        .runtime
        .state(id)
        .unwrap()
        .edit_key()
        .expect("commit key");
    assert_eq!(old_key.seat, SECONDARY);
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        old_key,
        WriteOutcome::Rejected(WriteRejection {
            code: "denied".into(),
            message: "nope".into(),
        }),
    ));
    let reopened_key = ui
        .runtime
        .state(id)
        .unwrap()
        .edit_key()
        .expect("reopened rejected draft");
    assert_eq!(
        ui.runtime.state(id).unwrap().draft_phase(),
        Some(DraftPhase::Editing)
    );

    // Retire SECONDARY and reconnect a brand-new player using the same SeatId.
    ui.tree.retire_input_seat(SECONDARY);
    assert!(
        ui.tree
            .set_focus_for_seat(ui.mount.root(), SECONDARY, editor)
    );
    let _ = ui.actions();
    assert!(
        ui.dispatch(InputEvent::Navigate {
            seat: SECONDARY,
            direction: NavDirection::Up,
            device: ActiveInputDevice::Gamepad,
        })
        .consumed
    );
    let new_key = ui
        .runtime
        .state(id)
        .unwrap()
        .edit_key()
        .expect("fresh commit after seat reuse");
    assert_eq!(new_key.seat, SECONDARY);
    assert_ne!(new_key, reopened_key);
    assert_ne!(new_key.tx, reopened_key.tx);
    assert_eq!(
        ui.runtime.state(id).unwrap().draft_phase(),
        Some(DraftPhase::Settling)
    );
}

#[test]
fn input_capture_binds_secondary_mouse_and_retires_on_seat_disconnect() {
    let mut ui = Ui::mount(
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
    );
    let trigger = ui.node("trigger");
    let id = ui.control("capture");
    ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
    assert!(
        ui.tree
            .set_focus_for_seat(ui.mount.root(), SECONDARY, trigger)
    );
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert!(ui.runtime.input_capture_is_armed(id));

    // A mouse button from MOUSE_A (bound to SECONDARY) must be captured by SECONDARY's arm.
    let point = ui.center(trigger);
    let response = ui.pointer(
        MOUSE_A,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Secondary,
            point,
        },
    );
    assert!(response.consumed);
    assert!(!ui.runtime.input_capture_is_armed(id));
    let actions = ui.actions();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                seat,
                mode: EditMode::Absolute(UiValue::Str(binding)),
                ..
            } if *seat == SECONDARY && binding.as_ref() == "Mouse(Secondary)"
        )),
        "expected Mouse(Secondary) commit on SECONDARY, got {actions:?}"
    );

    // Arm again on SECONDARY, retire the seat, then reconnect a new player on SECONDARY.
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert!(ui.runtime.input_capture_is_armed(id));
    ui.tree.retire_input_seat(SECONDARY);
    assert!(
        ui.tree
            .set_focus_for_seat(ui.mount.root(), SECONDARY, trigger)
    );
    let _ = ui.actions();
    let stale_key = ui.dispatch(InputEvent::Navigate {
        seat: SECONDARY,
        direction: NavDirection::Right,
        device: ActiveInputDevice::Gamepad,
    });
    assert!(!stale_key.consumed);
    assert!(!ui.runtime.input_capture_is_armed(id));
}

#[test]
fn slot_transfer_isolates_same_seat_mice_and_retires_disconnected_pickups() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        action picked(RowKey)
        action moved(Object)
        action transfer_cancelled(RowKey)
        template Main {
            slot_transfer {
                key: "bag"
                on pickup(key) => emit picked(key)
                on transfer(req) => emit moved(req)
                on cancel(key) => emit transfer_cancelled(key)
                row {
                    box @part(slot) { key: "s1"; item-key: "sword"; width: 60px; height: 60px }
                    box @part(slot) { key: "s2"; item-key: "shield"; width: 60px; height: 60px }
                }
            }
        }
        "#,
        &[],
    );
    let id = ui.control("bag");
    let s1 = ui.node("s1");
    let s2 = ui.node("s2");
    ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
    ui.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);

    let p1 = ui.center(s1);
    let p2 = ui.center(s2);
    assert!(
        ui.pointer(
            MOUSE_A,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: p1,
            }
        )
        .consumed
    );
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), Some("sword"));
    let _ = ui.actions();

    // Unrelated MOUSE_B on the same seat cannot cancel or drop MOUSE_A's drag.
    let _ = ui.pointer(
        MOUSE_B,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
    );
    let _ = ui.pointer(
        MOUSE_B,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: p2,
        },
    );
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), Some("sword"));

    // MOUSE_A finishes the transfer cleanly.
    assert!(
        ui.pointer(
            MOUSE_A,
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: p2,
            }
        )
        .consumed
    );
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), None);
    let actions = ui.actions();
    assert!(
        actions
            .iter()
            .any(|action| ui.trigger_name(action) == Some(("moved", SECONDARY))),
        "{actions:?}"
    );

    // Pick with gamepad on SECONDARY, retire SECONDARY, then reconnect: new player must NOT commit old pick.
    assert!(ui.tree.set_focus_for_seat(ui.mount.root(), SECONDARY, s1));
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), Some("sword"));
    let _ = ui.actions();

    ui.tree.retire_input_seat(SECONDARY);
    assert!(ui.tree.set_focus_for_seat(ui.mount.root(), SECONDARY, s2));
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert_eq!(ui.runtime.slot_transfer_picked_key(id), Some("shield"));
    let actions = ui.actions();
    assert!(
        actions
            .iter()
            .all(|action| ui.trigger_name(action).map(|(n, _)| n) != Some("moved")),
        "retired pickup must not transfer for a reconnected seat: {actions:?}"
    );
}

#[test]
fn number_wheel_attributes_commit_to_secondary_mouse_seat() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        extern amount: Number
        template Main {
            drag_number {
                key: "num"
                value <=> amount
                wheel-adjust: true
                min: 0; max: 100; step: 1
                text_input @part(input) { key: "editor"; width: 100px; height: 28px }
            }
        }
        "#,
        &[("amount", UiValue::F64(10.0))],
    );
    ui.tree.set_pointer_device_seat(MOUSE_A, SECONDARY);
    let point = ui.center(ui.node("editor"));
    let _ = ui.pointer(
        MOUSE_A,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            point,
            delta: [0.0, -12.0],
            modifiers: Modifiers::default(),
        },
    );
    let actions = ui.actions();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                seat,
                source_kind: ChangeSource::Mouse,
                mode: EditMode::Absolute(UiValue::F64(value)),
                ..
            } if *seat == SECONDARY && (*value - 11.0).abs() < 1e-6
        )),
        "expected wheel commit on SECONDARY, got {actions:?}"
    );
}

#[test]
fn binding_capture_ignores_modifier_lock_and_unidentified_keys_until_chord() {
    for allow in [true, false] {
        let source = format!(
            r#"@fret(1)
            extern binding: String
            template Main {{
                input_capture {{ key: "capture"; value <=> binding; allow-modifiers: {allow}
                    button @part(trigger) {{ key: "trigger"; width: 80px; height: 25px }}
                }}
            }}
        "#
        );
        let mut ui = Ui::mount(&source, &[("binding", "Unset".into())]);
        let trigger = ui.node("trigger");
        let id = ui.control("capture");
        assert!(ui.tree.set_focus_in(ui.mount.root(), trigger));
        assert!(ui.dispatch(confirm(SeatId::PRIMARY)).consumed);
        let ctrl = fret_core::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        for key in [
            fret_core::KeyCode::Modifier,
            fret_core::KeyCode::CapsLock,
            fret_core::KeyCode::NumLock,
            fret_core::KeyCode::Unidentified,
        ] {
            assert!(
                ui.dispatch(InputEvent::KeyDown {
                    stroke: fret_core::KeyStroke::logical(key, ctrl),
                    repeat: false
                })
                .consumed
            );
            assert!(ui.runtime.input_capture_is_armed(id));
            assert!(ui.actions().is_empty());
        }
        assert!(
            ui.dispatch(InputEvent::KeyDown {
                stroke: fret_core::KeyStroke::logical(
                    fret_core::KeyCode::Character("k".into()),
                    ctrl
                ),
                repeat: false
            })
            .consumed
        );
        assert!(!ui.runtime.input_capture_is_armed(id));
        let expected = if allow { "Ctrl+Key(K)" } else { "Key(K)" };
        assert_eq!(ui.actions().iter().filter(|action| matches!(action, UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(value), .. } if value.as_str() == Some(expected))).count(), 1);
    }
}

#[test]
fn first_frame_after_seat_retirement_clears_capture_and_pick_projections() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        template Main {
            col {
                slot_transfer {
                    box @part(slot) { key: "slot"; item-key: "item"; width: 80px; height: 25px }
                }
                input_capture {
                    button @part(trigger) { key: "trigger"; width: 80px; height: 25px }
                }
            }
        }
    "#,
        &[],
    );
    for node in ["slot", "trigger"] {
        assert!(
            ui.tree
                .set_focus_for_seat(ui.mount.root(), SECONDARY, ui.node(node))
        );
        assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    }
    let slot = ui.node("slot");
    let trigger = ui.node("trigger");
    assert_eq!(ui.tree.state_attr(slot, "data-picked"), Some("true"));
    assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), Some("true"));
    ui.tree.retire_input_seat(SECONDARY);
    ui.runtime.advance(
        &mut ui.tree,
        &mut ui.store,
        1,
        std::time::Duration::from_millis(16),
    );
    assert_eq!(ui.tree.state_attr(slot, "data-picked"), None);
    assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), None);
}

#[test]
fn input_capture_binds_secondary_gamepad_button_isolated_from_primary() {
    let mut ui = Ui::mount(
        r#"@fret(1)
        extern binding: String
        template Main {
            input_capture {
                key: "capture"
                value <=> binding
                button @part(trigger) { key: "trigger"; width: 100px; height: 32px }
            }
        }
        "#,
        &[("binding", "Unset".into())],
    );
    let trigger = ui.node("trigger");
    let id = ui.control("capture");
    assert!(
        ui.tree
            .set_focus_for_seat(ui.mount.root(), SECONDARY, trigger)
    );
    assert!(ui.dispatch(confirm(SECONDARY)).consumed);
    assert!(ui.runtime.input_capture_is_armed(id));

    // PRIMARY gamepad button must not disarm or commit SECONDARY's capture.
    let primary_resp = ui.dispatch(InputEvent::GamepadButton {
        seat: SeatId::PRIMARY,
        button: KeyCode::GamepadNorth,
        pressed: true,
        repeat: false,
    });
    assert!(!primary_resp.consumed);
    assert!(ui.runtime.input_capture_is_armed(id));
    assert!(ui.actions().is_empty());

    // SECONDARY release and repeat are swallowed without committing.
    assert!(
        ui.dispatch(InputEvent::GamepadButton {
            seat: SECONDARY,
            button: KeyCode::GamepadWest,
            pressed: false,
            repeat: false,
        })
        .consumed
    );
    assert!(
        ui.dispatch(InputEvent::GamepadButton {
            seat: SECONDARY,
            button: KeyCode::GamepadWest,
            pressed: true,
            repeat: true,
        })
        .consumed
    );
    assert!(ui.runtime.input_capture_is_armed(id));
    assert!(ui.actions().is_empty());

    // Fresh SECONDARY press commits "Gamepad(West)" on SECONDARY.
    let secondary_resp = ui.dispatch(InputEvent::GamepadButton {
        seat: SECONDARY,
        button: KeyCode::GamepadWest,
        pressed: true,
        repeat: false,
    });
    assert!(secondary_resp.consumed);
    assert_eq!(secondary_resp.seat, SECONDARY);
    assert!(!ui.runtime.input_capture_is_armed(id));
    let actions = ui.actions();
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                seat,
                source_kind: ChangeSource::Gamepad,
                mode: EditMode::Absolute(UiValue::Str(binding)),
                ..
            } if *seat == SECONDARY && binding.as_ref() == "Gamepad(West)"
        )),
        "expected Gamepad(West) commit on SECONDARY, got {actions:?}"
    );
}
