#![forbid(unsafe_code)]

use std::time::Duration;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, WriteOutcome};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputDeviceId, InputEvent, InputResponse, KeyCode,
    KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction,
    UiTree,
    behaviors::{FocusScope, Interaction},
    input::{ControlKeys, GamepadAxis, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, frame::SettlementOutcome, parse_blueprint, patch::MountedBlueprint,
};

const SECONDARY: SeatId = SeatId(2);
const MOUSE: InputDeviceId = InputDeviceId(42);

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, initial: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in initial {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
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
        tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 320.0])));
        base.sync_layout(&mut tree);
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

    fn focus(&mut self, seat: SeatId, node: NodeId) {
        assert!(self.tree.set_focus_for_seat(self.mount.root(), seat, node));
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

    fn pointer(&mut self, event: InputEvent) -> InputResponse {
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
            (Some(MOUSE), None),
        )
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    }

    fn value(&self, key: &str) -> &UiValue {
        let control = self.base.control(self.node(key)).unwrap();
        self.base.state(control).unwrap().accepted_value()
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn assert_trigger(&self, action: &UiAction, name: &str, seat: SeatId) {
        assert!(
            matches!(action, UiAction::Trigger { action, seat: owner, .. }
            if self.store.action_interner().resolve(*action) == Some(name) && *owner == seat),
            "expected {name} from {seat:?}, got {action:?}"
        );
    }

    fn secondary_space(&mut self, down: bool) {
        // KeyDown and KeyUp in Core's default dispatcher select the primary seat. Exercise
        // the host continuation with a real Core control-key claim for the secondary seat.
        let root = self.mount.root();
        let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
        let claim = navigate(SECONDARY, NavDirection::Right);
        let snapshot = self.base.capture_input(&self.tree, &claim);
        let event = if down {
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            }
        } else {
            assert!(
                self.tree
                    .cancel_control_space_on_key_up_for_seat(root, SECONDARY, &stroke)
            );
            InputEvent::KeyUp { stroke }
        };
        let mut response = self.tree.dispatch(root, claim, Default::default());
        assert_eq!(response.seat, SECONDARY);
        assert_eq!(
            self.tree.input_control_key(),
            self.tree.focused_for_seat(SECONDARY)
        );
        self.base.route_host_input(
            &mut self.tree,
            &mut self.store,
            root,
            &event,
            snapshot,
            &mut response,
        );
    }
}

fn navigate(seat: SeatId, direction: NavDirection) -> InputEvent {
    InputEvent::Navigate {
        seat,
        direction,
        device: ActiveInputDevice::Gamepad,
    }
}

fn key_down(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

#[test]
fn space_presses_and_retirement_are_independent_per_seat() {
    let mut ui = Scene::new(
        r#"@fret(1)
        action first()
        action second()
        template Main {
            col {
                base_button { key: "first"; on press => emit first() }
                base_button { key: "second"; on press => emit second() }
            }
        }
        "#,
        &[],
    );
    let first = ui.node("first");
    let second = ui.node("second");
    ui.tree
        .set_control_keys(second, ControlKeys::SPACE | ControlKeys::HORIZONTAL);
    ui.focus(SeatId::PRIMARY, first);
    ui.focus(SECONDARY, second);
    let active = |tree: &UiTree, node| tree.pseudo_state(node).contains(PseudoState::ACTIVE);
    let up = || InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Default::default()),
    };

    assert!(ui.send(key_down(KeyCode::Space)).consumed);
    ui.secondary_space(true);
    assert!(active(&ui.tree, first));
    assert!(active(&ui.tree, second));
    ui.secondary_space(false);
    assert!(active(&ui.tree, first));
    assert!(!active(&ui.tree, second));
    assert!(ui.send(up()).consumed);
    let actions = ui.actions();
    assert_eq!(actions.len(), 2);
    ui.assert_trigger(&actions[0], "second", SECONDARY);
    ui.assert_trigger(&actions[1], "first", SeatId::PRIMARY);

    assert!(ui.send(key_down(KeyCode::Space)).consumed);
    ui.secondary_space(true);
    ui.tree.retire_input_seat(SECONDARY);
    ui.focus(SECONDARY, second);
    ui.base.sync_layout(&mut ui.tree);
    assert!(active(&ui.tree, first));
    assert!(!active(&ui.tree, second));
    assert!(!ui.tree.cancel_control_space_on_key_up_for_seat(
        ui.mount.root(),
        SECONDARY,
        &KeyStroke::logical(KeyCode::Space, Default::default()),
    ));
    assert!(ui.send(up()).consumed);
    let actions = ui.actions();
    assert_eq!(actions.len(), 1);
    ui.assert_trigger(&actions[0], "first", SeatId::PRIMARY);
}

#[test]
fn toggle_space_writes_with_the_secondary_seat() {
    let mut ui = Scene::new(
        r#"@fret(1)
        extern enabled: Bool
        template Main {
            toggle {
                key: "toggle"
                value <=> enabled
                box @part(trigger) { key: "trigger" }
            }
        }
        "#,
        &[("enabled", UiValue::Bool(false))],
    );
    let trigger = ui.node("trigger");
    ui.tree
        .set_control_keys(trigger, ControlKeys::SPACE | ControlKeys::HORIZONTAL);
    ui.focus(SECONDARY, trigger);
    ui.secondary_space(true);
    assert!(ui.tree.control_space_pressed_for_seat(SECONDARY, trigger));
    assert!(ui.actions().is_empty());
    ui.secondary_space(false);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [
            UiAction::SetPath { phase: EditPhase::Begin, seat: SECONDARY, tx: begin, .. },
            UiAction::SetPath {
                source,
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::Bool(true)),
                seat: SECONDARY,
                tx: commit,
                ..
            },
        ] if *source == ui.node("toggle") && begin == commit),
        "{actions:?}"
    );
}

#[test]
fn retiring_and_reusing_a_seat_cancels_its_hold_before_the_next_tick() {
    let mut ui = Scene::new(
        r#"@fret(1)
        action held()
        template Main {
            hold_button {
                key: "hold"; hold-ms: 100; hold-key: "r2"
                on press => emit held()
                box @part(trigger) { key: "trigger" }
            }
        }
        "#,
        &[],
    );
    let trigger = ui.node("trigger");
    let squeeze = || InputEvent::GamepadAxis {
        seat: SECONDARY,
        axis: GamepadAxis::R2,
        value: 1.0,
    };
    ui.focus(SECONDARY, trigger);
    assert!(ui.send(squeeze()).consumed);
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("holding"));

    ui.tree.retire_input_seat(SECONDARY);
    ui.focus(SECONDARY, trigger);
    ui.base.sync_layout(&mut ui.tree);
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("idle"));
    for frame in 1..=2 {
        ui.base.advance(
            &mut ui.tree,
            &mut ui.store,
            frame,
            Duration::from_millis(50),
        );
    }
    assert!(ui.actions().is_empty());

    assert!(ui.send(squeeze()).consumed);
    for frame in 3..=4 {
        ui.base.advance(
            &mut ui.tree,
            &mut ui.store,
            frame,
            Duration::from_millis(50),
        );
    }
    let actions = ui.actions();
    assert_eq!(actions.len(), 1);
    ui.assert_trigger(&actions[0], "held", SECONDARY);
}

#[test]
fn queued_tab_activation_requires_the_original_seat() {
    for retire in [false, true] {
        let mut ui = Scene::new(
            r#"@fret(1)
            state selected: String = "a"
            action select(Value?)
            template Main {
                tabs {
                    value: selected
                    on change(value) => emit select(value)
                    box @part(tab) { key: "a" }
                    box @part(tab) { key: "b" }
                    box @part(tab) { key: "c" }
                    box @part(panel) { item-key: "a" }
                    box @part(panel) { item-key: "b" }
                    box @part(panel) { item-key: "c" }
                }
            }
            "#,
            &[],
        );
        let [a, b, c] = [ui.node("a"), ui.node("b"), ui.node("c")];
        ui.focus(SeatId::PRIMARY, a);
        assert!(
            ui.send(key_down(KeyCode::Arrow(NavDirection::Right)))
                .consumed
        );
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }]
            if value.as_str() == Some("b"))
        );
        let edit = ui.base.edit_key_for_action(&actions[0]).unwrap();

        ui.focus(SECONDARY, b);
        assert!(ui.send(navigate(SECONDARY, NavDirection::Right)).consumed);
        assert_eq!(ui.tree.focused_for_seat(SECONDARY), Some(c));
        assert!(ui.actions().is_empty());
        if retire {
            let focus_revision = ui.tree.focus_revision_for_seat(SECONDARY);
            ui.tree.retire_input_seat(SECONDARY);
            ui.focus(SECONDARY, b);
            ui.focus(SECONDARY, c);
            assert_eq!(ui.tree.focus_revision_for_seat(SECONDARY), focus_revision);
        }

        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            edit,
            WriteOutcome::Accepted {
                canonical: "b".into(),
                revision: 10,
            },
        ));
        let actions = ui.actions();
        if retire {
            assert!(actions.is_empty(), "retired tab activation: {actions:?}");
        } else {
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }]
                if value.as_str() == Some("c"))
            );
            ui.assert_trigger(&actions[0], "select", SECONDARY);
        }
    }
}

#[test]
fn form_submit_waiting_for_a_text_receipt_requires_the_original_seat() {
    for retire in [false, true] {
        let mut ui = Scene::new(
            r#"@fret(1)
            extern title: String
            action save()
            template Main {
                form {
                    on submit => emit save()
                    field {
                        text_area @part(input) {
                            key: "editor"
                            primary-enter-submit: true
                            value <=> title using blur
                            height: 48px
                        }
                    }
                    box @part(trigger) { key: "save"; height: 32px }
                }
            }
            "#,
            &[("title", UiValue::from("Draft"))],
        );
        let editor = ui.node("editor");
        let occupant = ui.tree.occupant_id(editor).unwrap();
        ui.focus(SeatId::PRIMARY, editor);
        assert!(ui.send(InputEvent::TextCommit(" changed".into())).consumed);
        assert!(ui.actions().is_empty());
        assert!(
            ui.send(InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    KeyCode::Enter,
                    ui.tree.shortcut_platform().primary_modifiers(),
                ),
                repeat: false,
            })
            .consumed
        );
        let actions = ui.actions();
        let [
            UiAction::SetPath {
                source,
                path,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                tx,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected only the editor commit, got {actions:?}");
        };
        assert_eq!(*source, editor);
        if retire {
            ui.tree.retire_input_seat(SeatId::PRIMARY);
            ui.focus(SeatId::PRIMARY, editor);
        }
        assert!(ui.store.set(*path, value.clone()));
        ui.base
            .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
            .unwrap();
        let outcome = SettlementOutcome::Applied {
            revision: ui.store.revision(*path).unwrap(),
        };
        ui.base
            .settle_native_text_commit(&mut ui.tree, occupant, *tx, outcome);
        let submitted = ui.actions();
        assert_eq!(submitted.len(), usize::from(!retire), "{submitted:?}");
        if retire {
            let save = ui.node("save");
            ui.focus(SeatId::PRIMARY, save);
            assert!(ui.send(key_down(KeyCode::Enter)).consumed);
            let actions = ui.actions();
            assert_eq!(actions.len(), 1);
            ui.assert_trigger(&actions[0], "save", SeatId::PRIMARY);
        } else {
            ui.assert_trigger(&submitted[0], "save", SeatId::PRIMARY);
        }
    }
}

#[test]
fn a_modal_focus_scope_applies_to_the_acting_seat() {
    for trapped in [SeatId::PRIMARY, SECONDARY] {
        let mut ui = Scene::new(
            r#"@fret(1)
            action pressed()
            action save()
            action revealed()
            template Main {
                col {
                    col { key: "scope"; button { key: "anchor"; height: 24px } }
                    base_button { key: "choice"; height: 24px; on press => emit pressed() }
                    form {
                        on submit => emit save()
                        box @part(trigger) { key: "save"; width: 100px; height: 24px }
                    }
                    drag_number {
                        key: "number"; default-value: 10.0; min: 0; max: 100; step: 1
                        text_input @part(input) { key: "number-input"; width: 100px; height: 24px }
                    }
                    typewriter {
                        text: "Continue"
                        on complete => emit revealed()
                        text("Continue") @part(text) {}
                        button @part(advance) { key: "advance"; width: 100px; height: 24px }
                    }
                }
            }
            "#,
            &[],
        );
        let scope = ui.node("scope");
        ui.tree.set_focus_scope(
            scope,
            Some(FocusScope {
                trap: true,
                ..Default::default()
            }),
        );
        ui.focus(trapped, ui.node("anchor"));
        ui.tree.set_pointer_device_seat(MOUSE, SECONDARY);
        let admitted = trapped != SECONDARY;
        for (key, intent) in [
            ("choice", Interaction::Activate),
            ("save", Interaction::Activate),
            ("advance", Interaction::Activate),
            ("number-input", Interaction::Edit),
        ] {
            assert_eq!(
                ui.tree
                    .can_interact_for_seat(ui.mount.root(), SECONDARY, ui.node(key), intent),
                admitted
            );
        }

        for key in ["choice", "save", "advance"] {
            let node = ui.node(key);
            let point = ui.center(node);
            ui.pointer(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
            ui.pointer(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
        }
        let editor = ui.node("number-input");
        if admitted {
            ui.focus(SECONDARY, editor);
        }
        let edit = ui.base.handle(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            ControlInput {
                target: editor,
                source: ActiveInputDevice::Gamepad.source(),
                seat: SECONDARY,
                event: ControlEvent::Commit(UiValue::F64(11.0)),
            },
        );
        assert_eq!(edit.is_some(), admitted);
        assert_eq!(
            ui.value("number"),
            &UiValue::F64(if admitted { 11.0 } else { 10.0 })
        );

        let actions = ui.actions();
        if admitted {
            assert_eq!(actions.len(), 3, "{actions:?}");
            for (action, name) in actions.iter().zip(["pressed", "save", "revealed"]) {
                ui.assert_trigger(action, name, SECONDARY);
            }
            assert!(ui.send(navigate(SECONDARY, NavDirection::Up)).consumed);
            assert_eq!(ui.value("number"), &UiValue::F64(12.0));
        } else {
            assert!(actions.is_empty(), "modal scope leaked input: {actions:?}");
        }
    }
}

#[test]
fn rtl_slider_increases_with_leftward_keys_and_drag() {
    let mut ui = Scene::new(
        r#"@fret(1)
        template Main {
            col { direction: "rtl"
                slider {
                    key: "slider"; min: 0; max: 100; step: 5; default-value: 40
                    box @part(track) { width: 240px; height: 32px
                        box @part(thumb) { key: "thumb"; width: 20px; height: 24px }
                    }
                }
            }
        }
        "#,
        &[],
    );
    let thumb = ui.node("thumb");
    ui.focus(SeatId::PRIMARY, thumb);
    for (direction, expected) in [(NavDirection::Left, 45.0), (NavDirection::Right, 40.0)] {
        assert!(ui.send(key_down(KeyCode::Arrow(direction))).consumed);
        assert_eq!(ui.value("slider"), &UiValue::F64(expected));
    }
    ui.tree.set_pointer_device_seat(MOUSE, SECONDARY);
    let start = ui.center(thumb);
    let end = [start[0] - 44.0, start[1]];
    ui.pointer(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start));
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(MOUSE, PointerId::Mouse)
            .unwrap()
            .target,
        thumb
    );
    ui.pointer(PointerPhase::Move([-44.0, 0.0]).at(PointerId::Mouse, end));
    ui.pointer(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
    assert_eq!(ui.value("slider"), &UiValue::F64(60.0));
    assert!(
        ui.tree
            .pointer_capture_for_device(MOUSE, PointerId::Mouse)
            .is_none()
    );
}

const RTL_TABS: &str = r#"@fret(1)
action close(RowKey)
template Main {
    col { direction: "rtl"
        tabs {
            key: "tabs"; default-value: "a"
            on close(tab) => emit close(tab.key)
            row @part(strip) {
                box @part(tab) { key: "a"; width: 48px; height: 24px }
                box @part(tab) { key: "b"; width: 48px; height: 24px }
            }
        }
    }
}
"#;

#[test]
fn rtl_tabs_move_focus_and_selection_together() {
    let mut ui = Scene::new(RTL_TABS, &[]);
    ui.focus(SeatId::PRIMARY, ui.node("a"));
    for (direction, key) in [(NavDirection::Left, "b"), (NavDirection::Right, "a")] {
        assert!(ui.send(key_down(KeyCode::Arrow(direction))).consumed);
        assert_eq!(ui.tree.focused(), Some(ui.node(key)));
        assert_eq!(ui.value("tabs").as_str(), Some(key));
    }
}

#[test]
fn middle_click_close_cannot_complete_for_a_reused_seat() {
    let mut ui = Scene::new(RTL_TABS, &[]);
    ui.tree.set_pointer_device_seat(MOUSE, SECONDARY);
    let point = ui.center(ui.node("b"));
    let down = || PointerPhase::Down(PointerButton::Middle).at(PointerId::Mouse, point);
    let up = || PointerPhase::Up(PointerButton::Middle).at(PointerId::Mouse, point);
    ui.pointer(down());
    ui.tree.retire_input_seat(SECONDARY);
    ui.tree.set_pointer_device_seat(MOUSE, SECONDARY);
    ui.pointer(up());
    assert!(ui.actions().is_empty());

    ui.pointer(down());
    ui.pointer(up());
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }]
        if value.as_str() == Some("b")),
        "{actions:?}"
    );
    ui.assert_trigger(&actions[0], "close", SECONDARY);
}

#[test]
fn rtl_slot_transfer_uses_logical_keys_and_physical_drop_targets() {
    let mut ui = Scene::new(
        r#"@fret(1)
        action moved(Object)
        template Main {
            col { direction: "rtl"
                slot_transfer {
                    on transfer(move) => emit moved(move)
                    row {
                        box @part(slot) { key: "first"; item-key: "first"; width: 48px; height: 32px }
                        box @part(slot) { key: "second"; item-key: "second"; width: 48px; height: 32px }
                    }
                }
            }
        }
        "#,
        &[],
    );
    let first = ui.node("first");
    let second = ui.node("second");
    ui.focus(SeatId::PRIMARY, first);
    assert!(
        ui.send(key_down(KeyCode::Arrow(NavDirection::Left)))
            .consumed
    );
    assert_eq!(ui.tree.focused(), Some(second));
    assert!(
        ui.send(key_down(KeyCode::Arrow(NavDirection::Right)))
            .consumed
    );
    assert_eq!(ui.tree.focused(), Some(first));

    ui.tree.set_pointer_device_seat(MOUSE, SECONDARY);
    let from = ui.center(first);
    let to = ui.center(second);
    assert!(to[0] < from[0]);
    ui.pointer(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, from));
    ui.pointer(PointerPhase::Move([to[0] - from[0], 0.0]).at(PointerId::Mouse, to));
    ui.pointer(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, to));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(UiValue::Object(payload)), .. }]
        if payload.get("from").and_then(UiValue::as_str) == Some("first")
        && payload.get("to").and_then(UiValue::as_str) == Some("second")),
        "{actions:?}"
    );
    ui.assert_trigger(&actions[0], "moved", SECONDARY);
}
