use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, ControlId};
use fret_core::{
    ActiveInputDevice, DispatchOptions, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, NodeKind, PointerButton, PointerId, SeatId, UiAction, UiTree, UiValue,
    input::GamepadAxis,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};

fn mount_base(
    source: &str,
) -> (
    UiTree,
    DataStore,
    fret_data::patch::MountedBlueprint,
    BaseRuntime,
) {
    mount_base_with_store(source, DataStore::new())
}

fn mount_base_with_store(
    source: &str,
    mut store: DataStore,
) -> (
    UiTree,
    DataStore,
    fret_data::patch::MountedBlueprint,
    BaseRuntime,
) {
    let program = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let mut tree = UiTree::new();
    let mounted = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mounted).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([800.0, 600.0])));
    (tree, store, mounted, runtime)
}

fn control_id(tree: &UiTree, runtime: &BaseRuntime, root: NodeId, key: &str) -> ControlId {
    let node = tree.find_by_key(root, key).unwrap();
    runtime.control(node).unwrap()
}

fn send(
    runtime: &mut BaseRuntime,
    tree: &mut UiTree,
    store: &mut DataStore,
    root: NodeId,
    event: InputEvent,
) -> InputResponse {
    runtime.dispatch(tree, store, root, event, DispatchOptions::default())
}

#[test]
fn typewriter_requires_a_confirmed_click_on_the_advance_button_or_body() {
    let source = r#"@fret(1)
    action revealed()
    action continued()
    export component Main() wraps headless::Typewriter {
        col(w: 260px, h: 240px, text: "A message", paused: true) {
            on complete => emit revealed()
            on advance => emit continued()
            text &body("A message", w: 160px, h: 32px, hit: .opaque) as part text
            row(w: 120px, h: 36px) as part advance {
                text &label("Advance", w: 84px, h: 28px)
            }
            frame &outside(w: 160px, h: 48px, hit: .opaque)
        }
    }"#;
    for key in ["label", "body"] {
        let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
        let root = mounted.root();
        let point = |key| crate::common::center(&tree, mounted.named_node(key).unwrap());
        let inside = point(key);
        let outside = point("outside");
        let delta = [outside[0] - inside[0], outside[1] - inside[1]];
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        let [press, release] = crate::common::click_events(inside);
        for expected in ["revealed", "continued"] {
            for event in [
                release.clone(),
                press.clone(),
                InputEvent::PointerMove {
                    id: pointer,
                    point: outside,
                    delta,
                },
                InputEvent::PointerUp {
                    id: pointer,
                    button,
                    point: outside,
                },
            ] {
                send(&mut runtime, &mut tree, &mut store, root, event);
            }
            let batch = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
            assert!(
                batch.actions.is_empty(),
                "{key} before {expected}: {:?}",
                batch.actions
            );

            for event in [press.clone(), release.clone()] {
                send(&mut runtime, &mut tree, &mut store, root, event);
            }
            let actions: Vec<_> = store
                .publish_frame(&mut tree, [&mut mounted])
                .unwrap()
                .into_actions()
                .collect();
            let [UiAction::Trigger { action, .. }] = actions.as_slice() else {
                panic!("{key}: expected {expected} once, got {actions:?}");
            };
            assert_eq!(store.action_interner().resolve(*action), Some(expected));
        }
    }
}

#[test]
fn slot_transfer_uses_raw_numpad_enter_for_pickup_and_placement() {
    let source = r#"@fret(1)
    struct Transfer { from: String; to: String }
    action moved(Transfer)
    export component Main() wraps headless::SlotTransfer {
        row &inventory {
            on transfer(from: source, to: destination) => emit moved({ from: source, to: destination })
            frame &left(item_key: "shield", w: 40px, h: 40px) as part slot
            frame &right(item_key: "sword", w: 40px, h: 40px) as part slot
        }
    }"#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let inventory = runtime
        .control(mounted.named_node("inventory").unwrap())
        .unwrap();
    let left = mounted.named_node("left").unwrap();
    let right = mounted.named_node("right").unwrap();
    let enter = crate::common::key_down(KeyCode::NumpadEnter);
    assert!(tree.set_focus_in(root, left));
    assert!(send(&mut runtime, &mut tree, &mut store, root, enter.clone()).consumed);
    assert_eq!(runtime.slot_transfer_picked_key(inventory), Some("shield"));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.set_focus_in(root, right));
    assert!(send(&mut runtime, &mut tree, &mut store, root, enter).consumed);
    assert_eq!(runtime.slot_transfer_picked_key(inventory), None);
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::Trigger { payload: Some(UiValue::Object(request)), source_kind: fret_core::ChangeSource::Keyboard, .. }
    ] if request["from"].as_str() == Some("shield") && request["to"].as_str() == Some("sword")),
        "{actions:?}"
    );
}

#[test]
fn keybind_capture_arms_on_raw_numpad_enter_without_recording_it() {
    let source = r#"@fret(1)
    extern binding: String
    export component Main() wraps headless::InputCapture {
        col &capture(value <=> binding) {
            row &trigger(w: 120px, h: 32px) as export part trigger {
                text("Capture")
            }
        }
    }"#;
    let mut store = DataStore::new();
    let path = store.path("binding");
    assert!(store.set(path, "Key(E)".into()));
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base_with_store(source, store);
    let root = mounted.root();
    runtime.sync_layout(&mut tree);
    let capture = runtime
        .control(mounted.named_node("capture").unwrap())
        .unwrap();
    let trigger = mounted.named_node("trigger").unwrap();
    assert!(tree.set_focus_in(root, trigger));
    for event in [
        crate::common::key_down(KeyCode::NumpadEnter),
        InputEvent::KeyUp {
            stroke: KeyStroke::logical(KeyCode::NumpadEnter, Default::default()),
        },
    ] {
        let response = send(&mut runtime, &mut tree, &mut store, root, event);
        assert!(
            response.consumed,
            "capture trigger {trigger:?}: {:?}",
            runtime.state(capture)
        );
    }
    assert!(runtime.input_capture_is_armed(capture));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        crate::common::key_down(KeyCode::Character("r".into())),
    );
    assert!(!runtime.input_capture_is_armed(capture));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { tx: begin, phase: fret_core::EditPhase::Begin, .. },
        UiAction::SetPath { path: edited, tx, phase: fret_core::EditPhase::Commit, mode: fret_core::EditMode::Absolute(UiValue::Str(chord)), .. },
    ] if begin == tx && *edited == path && chord.as_ref() == "Key(R)"),
        "{actions:?}"
    );
}

#[test]
fn hold_button_supports_arbitrary_key_gamepad_trigger_and_smooth_decay() {
    let source = r#"@fret(1)
    action fired()
    template Main {
        hold_button {
            key: "hold_e"
            hold-ms: 400
            decay-rate: 1.0
            hold-key: "e"
            on press => emit fired()
            box @part(trigger) { key: "trig_e"; width: 100px; height: 40px }
        }
        hold_button {
            key: "hold_r2"
            hold-ms: 300
            decay-rate: 0.0
            hold-key: "r2"
            on press => emit fired()
            box @part(trigger) { key: "trig_r2"; width: 100px; height: 40px }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let trig_e = tree.find_by_key(root, "trig_e").unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_e));

    let e_stroke = KeyStroke {
        key: KeyCode::Character("e".into()),
        modifiers: Modifiers::default(),
        physical_key: None,
    };
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: e_stroke.clone(),
            repeat: false,
        },
    );
    let mut frame = 1u64;
    for _ in 0..4 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    assert_eq!(tree.state_attr(trig_e, "data-state"), Some("holding"));

    // Release early -> decays smoothly over 100ms (still partial progress), then re-press and finish.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyUp {
            stroke: e_stroke.clone(),
        },
    );
    for _ in 0..2 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    assert_eq!(tree.state_attr(trig_e, "data-state"), Some("holding"));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: e_stroke,
            repeat: false,
        },
    );
    for _ in 0..6 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions
            .iter()
            .any(|action| matches!(action.action, UiAction::Trigger { .. })),
        "resumed decayed hold must fire once reaching full duration"
    );

    // Gamepad analog R2 trigger hold.
    let trig_r2 = tree.find_by_key(root, "trig_r2").unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_r2));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::R2,
            value: 0.9,
        },
    );
    for _ in 0..6 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions
            .iter()
            .any(|action| matches!(action.action, UiAction::Trigger { .. })),
        "gamepad R2 hold must fire on duration completion"
    );
}

#[test]
fn hold_button_pointer_and_confirm_resume_smooth_decay_and_survive_pointer_leave() {
    let source = r#"@fret(1)
    action fired()
    template Main {
        hold_button {
            key: "hold_ptr"
            hold-ms: 400
            decay-rate: 1.0
            on press => emit fired()
            box @part(trigger) { key: "trig_ptr"; width: 100px; height: 40px }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let trig = tree.find_by_key(root, "trig_ptr").unwrap();
    let rect = tree.bounds(trig).unwrap();
    let center = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];

    // 1. Pointer hold for 200ms (halfway), then release early.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: center,
            button: PointerButton::Primary,
        },
    );
    let mut frame = 1u64;
    for _ in 0..4 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    assert_eq!(tree.state_attr(trig, "data-state"), Some("holding"));

    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: center,
            button: PointerButton::Primary,
        },
    );
    // Moving the pointer out of the window during smooth decay must not snap decay progress to zero.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
    for _ in 0..2 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    assert_eq!(
        tree.state_attr(trig, "data-state"),
        Some("holding"),
        "decaying pointer hold should stay active after PointerLeave until elapsed decays to zero"
    );

    // 2. Re-press with pointer mid-decay (~100ms remaining progress -> needs 300ms, NOT full 400ms).
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: center,
            button: PointerButton::Primary,
        },
    );
    for _ in 0..6 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions
            .iter()
            .any(|action| matches!(action.action, UiAction::Trigger { .. })),
        "pointer re-press during smooth decay must resume progress and fire after remaining duration"
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: center,
            button: PointerButton::Primary,
        },
    );

    // 3. Keyboard hold -> early release -> Confirm mid-decay resumes from partial progress.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig));
    let enter = KeyStroke {
        key: KeyCode::Enter,
        modifiers: Modifiers::default(),
        physical_key: None,
    };
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: enter.clone(),
            repeat: false,
        },
    );
    for _ in 0..4 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyUp { stroke: enter },
    );
    for _ in 0..2 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    assert_eq!(tree.state_attr(trig, "data-state"), Some("holding"));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
    );
    for _ in 0..6 {
        runtime.advance(&mut tree, &mut store, frame, Duration::from_millis(50));
        frame += 1;
    }
    // Second Confirm commits once the resumed Confirm hold reaches full duration.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions
            .iter()
            .any(|action| matches!(action.action, UiAction::Trigger { .. })),
        "Confirm during smooth decay must resume progress and fire after remaining duration"
    );
}

#[test]
fn radial_menu_handles_gamepad_stick_snapback_guard_dpad_ring_step_and_confirm() {
    let source = r#"@fret(1)
    action picked(String)
    template Main {
        radial_menu {
            key: "wheel"
            width: 240px
            height: 240px
            deadzone: 0.25
            value: ""
            on change(id) => {
                if (id != null) { emit picked(id ?? "") }
            }
            box @part(item) { key: "east"; item-key: "east"; width: 40px; height: 24px }
            box @part(item) { key: "south"; item-key: "south"; width: 40px; height: 24px }
            box @part(item) { key: "west"; item-key: "west"; width: 40px; height: 24px }
            box @part(item) { key: "north"; item-key: "north"; width: 40px; height: 24px }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let wheel_node = tree.find_by_key(root, "wheel").unwrap();
    let east = tree.find_by_key(root, "east").unwrap();
    let south = tree.find_by_key(root, "south").unwrap();
    let west = tree.find_by_key(root, "west").unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, wheel_node));

    // Flick stick strongly East (+0.95, 0.0) at t=1.00s.
    tree.tick_caret(1.00);
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::RightStickX,
            value: 0.95,
        },
    );
    assert!(
        tree.pseudo_state(east)
            .contains(fret_core::PseudoState::SELECTED)
    );

    // Stick returns into deadzone at t=1.01s, then recoils opposite West (-0.55) at t=1.03s (within 80ms lockout).
    tree.tick_caret(0.01);
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::RightStickX,
            value: 0.05,
        },
    );
    tree.tick_caret(0.02);
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::RightStickX,
            value: -0.55,
        },
    );
    // Snap-back lockout MUST preserve East and reject recoil West!
    assert!(
        tree.pseudo_state(east)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert!(
        !tree
            .pseudo_state(west)
            .contains(fret_core::PseudoState::SELECTED)
    );

    // D-pad Right steps clockwise from East -> South.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(
        tree.pseudo_state(south)
            .contains(fret_core::PseudoState::SELECTED)
    );

    // Pressing and releasing L2 confirms the currently aimed sector ("south").
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::L2,
            value: 1.0,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::GamepadAxis {
            seat: SeatId::PRIMARY,
            axis: GamepadAxis::L2,
            value: 0.0,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        &action.action,
        UiAction::Trigger { payload: Some(UiValue::Str(s)), .. } if s.as_ref() == "south"
    )));
}

#[test]
fn typewriter_reveals_post_shaping_without_reflow_and_honors_reduced_motion() {
    let source = r#"@fret(1)
    action done()
    action next_line()
    template Main {
        typewriter {
            key: "tw"
            text: "Hi, hero!"
            speed: 20
            on complete => emit done()
            on advance => emit next_line()
            text("Hi, hero!") @part(text) { key: "tw_text"; width: 120px }
            button @part(advance) { key: "tw_btn"; width: 60px; height: 24px }
        }
        typewriter {
            key: "tw_rm"
            text: "Instant text"
            speed: 5
            reduced-motion: true
            text("Instant text") @part(text) { key: "tw_rm_text" }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let tw_id = control_id(&tree, &runtime, root, "tw");
    let tw_text = tree.find_by_key(root, "tw_text").unwrap();
    let tw_rm_text = tree.find_by_key(root, "tw_rm_text").unwrap();

    // Reduced-motion typewriter immediately shows full text (visible_chars == None).
    assert_eq!(
        tree.text_style(tw_rm_text).and_then(|s| s.visible_chars),
        None
    );

    // Normal typewriter keeps full authored text on node and advances visible_chars via OneShotDeadline.
    runtime.arm_typewriter(&tree, tw_id);
    assert_eq!(
        tree.kind(tw_text),
        Some(&NodeKind::Text("Hi, hero!".into()))
    );
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        Some(0)
    );

    runtime.advance(&mut tree, &mut store, 1, Duration::from_millis(120));
    let revealed = runtime.typewriter_visible_chars(tw_id).unwrap();
    assert!(
        (2..9).contains(&revealed),
        "partial reveal expected, got {revealed}"
    );
    assert_eq!(
        tree.kind(tw_text),
        Some(&NodeKind::Text("Hi, hero!".into()))
    );

    // Confirm once skips to complete; confirm again emits advance.
    let tw_btn = tree.find_by_key(root, "tw_btn").unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, tw_btn));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(tree.text_style(tw_text).and_then(|s| s.visible_chars), None);
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert_eq!(actions.len(), 1);

    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert_eq!(actions.len(), 1);
}

#[test]
fn slot_transfer_unifies_gamepad_pick_move_swap_cancel_and_pointer_drag() {
    let source = r#"@fret(1)
    action moved(Object)
    action cancelled(RowKey)
    template Main {
        slot_transfer {
            key: "inv"
            on transfer(p) => emit moved(p)
            on cancel(k) => emit cancelled(k)
            row {
                box @part(slot) { key: "s0"; item-key: "sword"; width: 50px; height: 50px }
                box @part(slot) { key: "s1"; item-key: "shield"; width: 50px; height: 50px }
            }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let inv_id = control_id(&tree, &runtime, root, "inv");
    let s0 = tree.find_by_key(root, "s0").unwrap();
    let s1 = tree.find_by_key(root, "s1").unwrap();

    // Gamepad pick -> cancel leaves zero orphaned state.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, s0));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_id), Some("sword"));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_id), None);

    // Gamepad pick sword -> navigate Right -> confirm on shield commits transfer.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(s1));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_id), None);
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        &action.action,
        UiAction::Trigger { payload: Some(UiValue::Object(obj)), .. }
            if obj.get("from").and_then(UiValue::as_str) == Some("sword")
                && obj.get("to").and_then(UiValue::as_str) == Some("shield")
    )));

    // Pointer drag from s1 back onto s0 also commits transfer cleanly.
    let b0 = tree.bounds(s0).unwrap();
    let b1 = tree.bounds(s1).unwrap();
    let p0 = [b0.x + b0.width * 0.5, b0.y + b0.height * 0.5];
    let p1 = [b1.x + b1.width * 0.5, b1.y + b1.height * 0.5];
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: p1,
            button: PointerButton::Primary,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: p0,
            delta: [p0[0] - p1[0], p0[1] - p1[1]],
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: p0,
            button: PointerButton::Primary,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        &action.action,
        UiAction::Trigger { payload: Some(UiValue::Object(obj)), .. }
            if obj.get("from").and_then(UiValue::as_str) == Some("shield")
                && obj.get("to").and_then(UiValue::as_str) == Some("sword")
    )));
}

#[test]
fn input_capture_rebinds_chords_and_cancels_without_leaking() {
    let source = r#"@fret(1)
    extern bind_key: String = "settings.interact"
    action cancelled()
    template Main {
        input_capture {
            key: "cap"
            value <=> bind_key
            on cancel => emit cancelled()
            button @part(trigger) { key: "cap_trig"; width: 100px; height: 32px }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let bind_path = store.path("settings.interact");
    let _ = store.set(bind_path, "Key(E)".into());
    let cap_id = control_id(&tree, &runtime, root, "cap");
    let trig = tree.find_by_key(root, "cap_trig").unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig));

    // Arm capture with Confirm.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(runtime.input_capture_is_armed(cap_id));

    // Cancel disarms without mutating bind_key and consumes event (does not leak).
    let cancel_resp = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(cancel_resp.consumed);
    assert!(!runtime.input_capture_is_armed(cap_id));
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();

    // Re-arm and press Ctrl+R -> proposes SetPath "Ctrl+Key(R)" and disarms.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Keyboard,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(runtime.input_capture_is_armed(cap_id));
    let capture_resp = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Character("r".into()),
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::default()
                },
                physical_key: None,
            },
            repeat: false,
        },
    );
    assert!(capture_resp.consumed);
    assert!(!runtime.input_capture_is_armed(cap_id));
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        &action.action,
        UiAction::SetPath {
            mode: fret_core::EditMode::Absolute(UiValue::Str(s)),
            ..
        } if s.as_ref() == "Ctrl+Key(R)"
    )));
}

#[test]
fn input_capture_intercepts_before_core_shortcuts_invalidates_on_blur_and_clears_all_seats() {
    let source = r#"@fret(1)
    extern bind_a: String = "settings.bind_a"
    extern bind_b: String = "settings.bind_b"
    action save() = "editor.save"
    action cancel_a()
    action cancel_b()
    keymap {
        @shortcut("Ctrl+S", save)
    }
    template Main {
        col {
            input_capture {
                key: "cap_a"
                value <=> bind_a
                on cancel => emit cancel_a()
                button @part(trigger) { key: "trig_a"; width: 100px; height: 32px }
            }
            input_capture {
                key: "cap_b"
                value <=> bind_b
                on cancel => emit cancel_b()
                button @part(trigger) { key: "trig_b"; width: 100px; height: 32px }
            }
            button { key: "other"; width: 100px; height: 32px }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let cap_a = control_id(&tree, &runtime, root, "cap_a");
    let cap_b = control_id(&tree, &runtime, root, "cap_b");
    let trig_a = tree.find_by_key(root, "trig_a").unwrap();
    let trig_b = tree.find_by_key(root, "trig_b").unwrap();
    let other = tree.find_by_key(root, "other").unwrap();

    let save_stroke = KeyStroke {
        key: KeyCode::Character("s".into()),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        physical_key: None,
    };

    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_a));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Keyboard,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(runtime.input_capture_is_armed(cap_a));

    let resp = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: save_stroke,
            repeat: false,
        },
    );
    assert!(resp.consumed);
    assert!(!runtime.input_capture_is_armed(cap_a));
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(actions.iter().any(|action| matches!(
        &action.action,
        UiAction::SetPath {
            mode: fret_core::EditMode::Absolute(UiValue::Str(s)),
            ..
        } if s.as_ref() == "Ctrl+Key(S)"
    )));
    assert!(
        !actions.iter().any(|action| matches!(
            &action.action,
            UiAction::Trigger { action: id, .. }
                if store.action_interner().resolve(*id) == Some("editor.save")
        )),
        "armed InputCapture must intercept BEFORE Core shortcuts can fire"
    );

    // Moving focus away programmatically invalidates the armed capture so the next key does NOT rebind A.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_a));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Keyboard,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(runtime.input_capture_is_armed(cap_a));
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, other));
    let _ = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("x".into()), Modifiers::default()),
            repeat: false,
        },
    );
    assert!(!runtime.input_capture_is_armed(cap_a));
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        !actions
            .iter()
            .any(|action| matches!(&action.action, UiAction::SetPath { .. })),
        "key after focus moved away must not commit a binding to A"
    );

    // Multi-seat WindowFocus(false) must disarm ALL armed captures on that surface.
    let p2 = SeatId(1);
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_a));
    assert!(tree.set_focus_for_seat(root, p2, trig_b));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: p2,
        },
    );
    assert!(runtime.input_capture_is_armed(cap_a));
    assert!(runtime.input_capture_is_armed(cap_b));

    let _ = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::WindowFocus(false),
    );
    assert!(!runtime.input_capture_is_armed(cap_a));
    assert!(!runtime.input_capture_is_armed(cap_b));
}

#[test]
fn typewriter_auto_schedules_on_mount_clears_explicit_empty_and_aligns_graphemes() {
    let source = r#"@fret(1)
    extern line: String = "dlg.line"
    extern paused: Bool = "dlg.paused"
    template Main {
        typewriter {
            key: "tw"
            text: line
            paused: paused
            speed: 10
            text("initial") @part(text) { key: "tw_text"; width: 120px }
        }
    }
    "#;
    let program = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let line_path = store.path("dlg.line");
    let paused_path = store.path("dlg.paused");
    let _ = store.set(line_path, "e\u{0301}X".into());
    let _ = store.set(paused_path, false.into());
    let mut mounted = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mounted).unwrap();
    let root = mounted.root();
    let tw_id = control_id(&tree, &runtime, root, "tw");
    let tw_text = tree.find_by_key(root, "tw_text").unwrap();

    // Regular mount WITHOUT arm_typewriter must already schedule a wake deadline!
    assert!(
        matches!(
            tree.surface_wake_demand(root, 0).demand,
            fret_core::WakeDemand::OneShotDeadline { .. }
        ),
        "mounted typewriter with non-empty text must schedule an initial wake demand automatically"
    );
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        Some(0)
    );

    // Advance 1 grapheme cluster ("e\u{0301}") at 10 chars/sec (100ms).
    runtime.advance(&mut tree, &mut store, 1, Duration::from_millis(100));
    assert_eq!(runtime.typewriter_visible_chars(tw_id), Some(1));
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        Some(1)
    );

    // Advance second grapheme ("X") -> completes cleanly at 2 graphemes (not 3 scalars!).
    runtime.advance(&mut tree, &mut store, 2, Duration::from_millis(100));
    assert_eq!(runtime.typewriter_visible_chars(tw_id), Some(2));
    assert_eq!(tree.text_style(tw_text).and_then(|s| s.visible_chars), None);

    // Explicitly setting text to "" must clear the owned text node instead of leaving old line.
    let _ = store.set(line_path, "".into());
    runtime
        .flush_with_mount_deltas(&mut tree, &mut store, &mut mounted, |_, _, _, _| {})
        .unwrap();
    assert_eq!(tree.kind(tw_text), Some(&NodeKind::Text("".into())));

    // Setting new line while paused does not schedule; unpausing auto-schedules.
    let _ = store.set(paused_path, true.into());
    let _ = store.set(line_path, "Go".into());
    runtime
        .flush_with_mount_deltas(&mut tree, &mut store, &mut mounted, |_, _, _, _| {})
        .unwrap();
    runtime.advance(&mut tree, &mut store, 3, Duration::from_millis(500));
    assert_eq!(runtime.typewriter_visible_chars(tw_id), Some(0));

    let _ = store.set(paused_path, false.into());
    runtime
        .flush_with_mount_deltas(&mut tree, &mut store, &mut mounted, |_, _, _, _| {})
        .unwrap();
    runtime.advance(&mut tree, &mut store, 4, Duration::from_millis(100));
    assert_eq!(runtime.typewriter_visible_chars(tw_id), Some(1));
}

#[test]
fn carousel_hiding_secondary_seat_slide_restores_only_that_seat_and_preserves_primary_focus() {
    let source = r#"@fret(1)
    extern page: Int = "car.page"
    template Main {
        col {
            button { key: "primary_btn"; width: 80px; height: 24px }
            carousel {
                key: "car"
                page <=> page
                box @part(slide) {
                    key: "s1"
                    button { key: "s1_btn"; width: 80px; height: 24px }
                }
                box @part(slide) {
                    key: "s2"
                    button { key: "s2_btn"; width: 80px; height: 24px }
                }
                button @part(dot) { key: "d1"; width: 20px; height: 20px }
                button @part(dot) { key: "d2"; width: 20px; height: 20px }
            }
        }
    }
    "#;
    let program = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let page_path = store.path("car.page");
    let _ = store.set(page_path, 1i64.into());
    let mut mounted = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mounted).unwrap();
    let root = mounted.root();
    let primary_btn = tree.find_by_key(root, "primary_btn").unwrap();
    let s1_btn = tree.find_by_key(root, "s1_btn").unwrap();
    let d2 = tree.find_by_key(root, "d2").unwrap();
    let p2 = SeatId(1);

    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, primary_btn));
    assert!(tree.set_focus_for_seat(root, p2, s1_btn));

    // Switch carousel to page 2 -> slide 1 hides.
    let _ = store.set(page_path, 2i64.into());
    runtime
        .flush_with_mount_deltas(&mut tree, &mut store, &mut mounted, |_, _, _, _| {})
        .unwrap();

    assert_eq!(
        tree.focused_for_seat(SeatId::PRIMARY),
        Some(primary_btn),
        "hiding a slide focused by seat 2 must NEVER steal primary seat focus"
    );
    assert_eq!(
        tree.focused_for_seat(p2),
        Some(d2),
        "seat 2 focus inside hidden slide must restore to active dot"
    );
}

#[test]
fn carousel_rescues_focus_when_nav_button_disables_at_boundary_and_ignores_disabled_arrows() {
    let source = r#"@fret(1)
    extern ro_page: Int = "ro.page"
    template Main {
        col {
            carousel {
                key: "car_with_dots"
                box @part(slide) { key: "a1"; width: 100px; height: 40px }
                box @part(slide) { key: "a2"; width: 100px; height: 40px }
                button @part(previous) { key: "prev_a"; width: 40px; height: 24px }
                button @part(next) { key: "next_a"; width: 40px; height: 24px }
                button @part(dot) { key: "dot_a1"; width: 16px; height: 16px }
                button @part(dot) { key: "dot_a2"; width: 16px; height: 16px }
            }
            carousel {
                key: "car_dotless"
                box @part(slide) { key: "b1"; width: 100px; height: 40px }
                box @part(slide) { key: "b2"; width: 100px; height: 40px }
                button @part(previous) { key: "prev_b"; width: 40px; height: 24px }
                button @part(next) { key: "next_b"; width: 40px; height: 24px }
            }
            carousel {
                key: "car_readonly"
                page: ro_page
                box @part(slide) { key: "c1"; width: 100px; height: 40px }
                box @part(slide) { key: "c2"; width: 100px; height: 40px }
                button @part(dot) { key: "dot_c1"; width: 16px; height: 16px }
                button @part(dot) { key: "dot_c2"; width: 16px; height: 16px }
            }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let prev_a = tree.find_by_key(root, "prev_a").unwrap();
    let next_a = tree.find_by_key(root, "next_a").unwrap();
    let next_b = tree.find_by_key(root, "next_b").unwrap();
    let prev_b = tree.find_by_key(root, "prev_b").unwrap();
    let car_readonly = tree.find_by_key(root, "car_readonly").unwrap();
    let _ = tree.node_mut(car_readonly).unwrap().edit_style(|s| {
        s.focus_mode = fret_core::FocusMode::All;
    });

    // 1. Activating Next on page 1/2 disables Next; focus must rescue to the opposite enabled nav button (Previous).
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, next_a));
    let enter = KeyStroke::logical(KeyCode::Enter, Modifiers::default());
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: enter.clone(),
            repeat: false,
        },
    );
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert_eq!(
        tree.focused_for_seat(SeatId::PRIMARY),
        Some(prev_a),
        "activating Next into the final slide must rescue focus to the opposite enabled Previous button"
    );

    // 2. Dotless carousel: activating Next into the final slide rescues focus to enabled Previous.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, next_b));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: enter,
            repeat: false,
        },
    );
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert_eq!(
        tree.focused_for_seat(SeatId::PRIMARY),
        Some(prev_b),
        "dotless carousel must rescue focus from disabled Next to enabled Previous"
    );

    // 3. Read-only (one-way `page: ro_page`) carousel must not advertise roving keys or trap arrows.
    let ro_path = store.path("ro.page");
    assert!(store.set(ro_path, 1i64.into()));
    runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
    let ro_id = control_id(&tree, &runtime, root, "car_readonly");
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, car_readonly));
    let left_resp = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Left), Modifiers::default()),
            repeat: false,
        },
    );
    assert!(
        tree.input_control_key().is_none(),
        "read-only carousel must not claim control keys"
    );
    assert!(
        !left_resp.consumed,
        "read-only carousel must not consume ArrowLeft when no spatial neighbor exists: {left_resp:?}"
    );
    let _ = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Modifiers::default()),
            repeat: false,
        },
    );
    assert!(
        tree.input_control_key().is_none(),
        "read-only carousel must not claim ArrowRight"
    );
    assert_eq!(runtime.state(ro_id).unwrap().accepted_value(), &1i64.into());
}

#[test]
fn slot_transfer_skips_disabled_slots_honors_rtl_isolates_seats_and_cancels_prior_pick() {
    let source = r#"@fret(1)
    action moved(Object)
    action picked(RowKey)
    action cancelled(RowKey)
    template Main {
        col {
            slot_transfer {
                key: "inv_ltr"
                on transfer(p) => emit moved(p)
                on pickup(k) => emit picked(k)
                on cancel(k) => emit cancelled(k)
                row {
                    box @part(slot) { key: "s0"; item-key: "sword"; width: 50px; height: 50px }
                    box @part(slot) { key: "s1"; item-key: "locked"; disabled: true; width: 50px; height: 50px }
                    box @part(slot) { key: "s2"; item-key: "shield"; width: 50px; height: 50px }
                }
            }
            slot_transfer {
                key: "inv_rtl"
                direction: "rtl"
                on transfer(p) => emit moved(p)
                row {
                    box @part(slot) { key: "r0"; item-key: "a"; width: 50px; height: 50px }
                    box @part(slot) { key: "r1"; item-key: "b"; disabled: true; width: 50px; height: 50px }
                    box @part(slot) { key: "r2"; item-key: "c"; width: 50px; height: 50px }
                }
            }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let inv_ltr = control_id(&tree, &runtime, root, "inv_ltr");
    let s0 = tree.find_by_key(root, "s0").unwrap();
    let s1 = tree.find_by_key(root, "s1").unwrap();
    let s2 = tree.find_by_key(root, "s2").unwrap();
    let r0 = tree.find_by_key(root, "r0").unwrap();
    let r2 = tree.find_by_key(root, "r2").unwrap();
    let p2 = SeatId(1);

    // 1. Disabled slot s1 is skipped by keyboard/gamepad focus step, and P2 cannot hijack P1's pick.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, s0));
    assert!(tree.set_focus_for_seat(root, p2, s2));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_ltr), Some("sword"));
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();

    // P2 pressing Confirm must NOT steal P1's active pick or commit a transfer.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: p2,
        },
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_ltr), Some("sword"));

    // P1 navigates Right from s0 -> skips disabled s1 -> lands on s2.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(s2));

    // Same-seat pointer press on s2 cancels prior keyboard/gamepad pick on s0 before picking s2.
    let b1 = tree.bounds(s1).unwrap();
    let b2 = tree.bounds(s2).unwrap();
    let p1_pt = [b1.x + b1.width * 0.5, b1.y + b1.height * 0.5];
    let p2_pt = [b2.x + b2.width * 0.5, b2.y + b2.height * 0.5];
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: p2_pt,
            button: PointerButton::Primary,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions.iter().any(|action| matches!(
            &action.action,
            UiAction::Trigger { payload: Some(UiValue::Str(s)), .. } if s.as_ref() == "sword"
        )),
        "starting a pointer drag while a keyboard pick is active must cancel the prior pick: {actions:?}"
    );
    assert_eq!(runtime.slot_transfer_picked_key(inv_ltr), Some("shield"));

    // Dragging over disabled slot s1 must NOT mark it as drop target, and dropping on s1 must cancel.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: p1_pt,
            delta: [p1_pt[0] - p2_pt[0], p1_pt[1] - p2_pt[1]],
        },
    );
    assert_ne!(tree.state_attr(s1, "data-drop-target"), Some("true"));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: p1_pt,
            button: PointerButton::Primary,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        !actions.iter().any(|action| matches!(
            &action.action,
            UiAction::Trigger {
                payload: Some(UiValue::Object(_)),
                ..
            }
        )),
        "dropping onto a disabled slot must NOT commit a transfer: {actions:?}"
    );

    // 2. RTL slot_transfer advances forward on Left and skips disabled middle slot r1.
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, r0));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Navigate {
            direction: NavDirection::Left,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert_eq!(
        tree.focused_for_seat(SeatId::PRIMARY),
        Some(r2),
        "RTL Left navigation should advance forward and skip disabled slot r1"
    );
}

#[test]
fn input_capture_swallows_key_repeats_arms_from_trigger_child_and_blocks_disabled() {
    let source = r#"@fret(1)
    extern bind_key: String = "settings.bind"
    extern disabled_key: String = "settings.disabled"
    action save() = "editor.save"
    keymap {
        @shortcut("Ctrl+S", save)
    }
    template Main {
        col {
            input_capture {
                key: "cap"
                value <=> bind_key
                button @part(trigger) {
                    key: "trig"
                    width: 120px
                    height: 32px
                    text("Bind") { key: "trig_label"; width: 60px; height: 20px }
                }
            }
            input_capture {
                key: "cap_disabled"
                value <=> disabled_key
                disabled: true
                button @part(trigger) {
                    key: "trig_disabled"
                    width: 120px
                    height: 32px
                }
            }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let cap = control_id(&tree, &runtime, root, "cap");
    let cap_disabled = control_id(&tree, &runtime, root, "cap_disabled");
    let trig_label = tree.find_by_key(root, "trig_label").unwrap();
    let trig_disabled = tree.find_by_key(root, "trig_disabled").unwrap();

    // 1. Clicking a child node inside `@part(trigger)` arms capture cleanly.
    let label_bounds = tree.bounds(trig_label).unwrap();
    let pt = [
        label_bounds.x + label_bounds.width * 0.5,
        label_bounds.y + label_bounds.height * 0.5,
    ];
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: pt,
            button: PointerButton::Primary,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: pt,
            button: PointerButton::Primary,
        },
    );
    assert!(
        runtime.input_capture_is_armed(cap),
        "clicking child text inside @part(trigger) must arm input_capture"
    );

    // 2. KeyDown auto-repeat (`repeat: true`) while armed must be swallowed without leaking shortcuts or disarming.
    let repeat_resp = send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Character("s".into()),
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::default()
                },
                physical_key: None,
            },
            repeat: true,
        },
    );
    assert!(
        repeat_resp.consumed,
        "key repeat while armed must be swallowed"
    );
    assert!(
        runtime.input_capture_is_armed(cap),
        "key repeat while armed must not prematurely disarm capture"
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions.is_empty(),
        "key repeat while armed must never leak into keymap shortcuts: {actions:?}"
    );

    // Cancel active capture, then verify disabled `input_capture` cannot be armed.
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Cancel {
            device: ActiveInputDevice::Keyboard,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(!runtime.input_capture_is_armed(cap));

    let _ = tree.set_focus_for_seat(root, SeatId::PRIMARY, trig_disabled);
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(
        !runtime.input_capture_is_armed(cap_disabled),
        "disabled input_capture must refuse to arm"
    );
}

#[test]
fn slow_typewriter_uses_monotonic_deadlines_and_keeps_the_remaining_wait_on_pause() {
    use fret_core::{FrameClockSample, WakeDemand};

    let source = r#"@fret(1)
    extern paused: Bool = "paused"
    template Main {
        typewriter { key: "tw"; text: "AB"; speed: 2; paused: paused
            text @part(text) { key: "text" }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let id = control_id(&tree, &runtime, root, "tw");
    let pause = store.path("paused");
    let ns = |ms: u64| ms * 1_000_000;
    let mut frame_epoch = 0;
    let mut frame = |runtime: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore, ms| {
        frame_epoch += 1;
        runtime.advance_with_timer_clock(
            tree,
            store,
            FrameClockSample {
                frame_epoch,
                monotonic_ns: ns(ms),
                dt_seconds: 0.1,
            },
        );
    };
    let wake = |runtime: &BaseRuntime, tree: &UiTree, ms| {
        runtime.surface_timer_wake_demand(tree, root, ns(ms)).demand
    };
    frame(&mut runtime, &mut tree, &mut store, 1000);
    assert_eq!(wake(&runtime, &tree, 1299).deadline_ns(), Some(ns(1500)));
    assert_eq!(runtime.typewriter_visible_chars(id), Some(0));

    runtime.sample_timer_time(&tree, ns(1300));
    assert!(store.set(pause, true.into()));
    runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert_eq!(wake(&runtime, &tree, 1300), WakeDemand::Parked);
    frame(&mut runtime, &mut tree, &mut store, 4000);
    assert_eq!(runtime.typewriter_visible_chars(id), Some(0));

    assert!(store.set(pause, false.into()));
    runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert_eq!(wake(&runtime, &tree, 4000).deadline_ns(), Some(ns(4200)));
    frame(&mut runtime, &mut tree, &mut store, 4199);
    assert_eq!(runtime.typewriter_visible_chars(id), Some(0));
    frame(&mut runtime, &mut tree, &mut store, 4200);
    assert_eq!(runtime.typewriter_visible_chars(id), Some(1));
    assert_eq!(wake(&runtime, &tree, 4200).deadline_ns(), Some(ns(4700)));
    frame(&mut runtime, &mut tree, &mut store, 4700);
    assert_eq!(runtime.typewriter_visible_chars(id), Some(2));
    assert_eq!(wake(&runtime, &tree, 4700), WakeDemand::Parked);
}

#[test]
fn reduced_motion_at_mount_completes_the_typewriter_once_for_either_source() {
    let source = r#"@fret(1)
    action done()
    extern reduced: Bool = "reduced"
    template Main {
        typewriter { key: "writer"; text: "Hello"; speed: 1; paused: true; reduced-motion: reduced
            on complete => emit done()
            text @part(text) { key: "text" }
        }
    }
    "#;
    for (tree_reduced, prop_reduced) in [(true, false), (false, true), (true, true)] {
        let mut tree = UiTree::new();
        tree.set_reduced_motion(tree_reduced);
        let mut store = DataStore::new();
        let reduced = store.path("reduced");
        assert!(store.set(reduced, prop_reduced.into()));
        let mut runtime = BaseRuntime::default();
        let mut mounted = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let writer = tree.find_by_key(mounted.root(), "writer").unwrap();
        let text = tree.find_by_key(mounted.root(), "text").unwrap();
        assert_eq!(
            runtime.typewriter_visible_chars(runtime.control(writer).unwrap()),
            Some(5)
        );
        assert_eq!(tree.text_style(text).unwrap().visible_chars, None);
        let actions = store
            .publish_frame(&mut tree, [&mut mounted])
            .unwrap()
            .actions;
        assert!(matches!(
            actions.as_slice(),
            [published] if matches!(published.action, UiAction::Trigger { source, .. } if source == writer)
        ));
        runtime.advance(&mut tree, &mut store, 1, Duration::from_secs(2));
        runtime.flush(&mut tree, &mut store, &mut mounted).unwrap();
        assert!(
            store
                .publish_frame(&mut tree, [&mut mounted])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn typewriter_honors_tree_reduced_motion_clicks_part_children_and_respects_disabled() {
    let source = r#"@fret(1)
    action done()
    action next_line()
    action disabled_next()
    template Main {
        col {
            typewriter {
                key: "tw"
                text: "Hello world!"
                speed: 10
                on complete => emit done()
                on advance => emit next_line()
                text("Hello world!") @part(text) { key: "tw_text"; width: 160px; height: 24px }
                button @part(advance) {
                    key: "tw_btn"
                    width: 80px
                    height: 24px
                    text("Next") { key: "tw_btn_label"; width: 40px; height: 16px }
                }
            }
            typewriter {
                key: "tw_disabled"
                text: "Locked line"
                speed: 10
                disabled: true
                on advance => emit disabled_next()
                text("Locked line") @part(text) { key: "tw_dis_text"; width: 160px; height: 24px }
                button @part(advance) { key: "tw_dis_btn"; width: 80px; height: 24px }
            }
        }
    }
    "#;
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    let tw_id = control_id(&tree, &runtime, root, "tw");
    let tw_text = tree.find_by_key(root, "tw_text").unwrap();
    let tw_btn_label = tree.find_by_key(root, "tw_btn_label").unwrap();
    let tw_dis_btn = tree.find_by_key(root, "tw_dis_btn").unwrap();

    // 1. Clicking child `<text>` inside `@part(advance)` reveals the full line cleanly.
    runtime.arm_typewriter(&tree, tw_id);
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        Some(0)
    );
    let btn_label_bounds = tree.bounds(tw_btn_label).unwrap();
    let click_pt = [
        btn_label_bounds.x + btn_label_bounds.width * 0.5,
        btn_label_bounds.y + btn_label_bounds.height * 0.5,
    ];
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: click_pt,
            button: PointerButton::Primary,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: click_pt,
            button: PointerButton::Primary,
        },
    );
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        None,
        "clicking child text inside @part(advance) must reveal the complete line"
    );
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();

    // 2. Disabled typewriter must NOT emit advance/complete on pointer click or Confirm.
    let dis_bounds = tree.bounds(tw_dis_btn).unwrap();
    let dis_pt = [
        dis_bounds.x + dis_bounds.width * 0.5,
        dis_bounds.y + dis_bounds.height * 0.5,
    ];
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            point: dis_pt,
            button: PointerButton::Primary,
        },
    );
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            point: dis_pt,
            button: PointerButton::Primary,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert!(
        actions.is_empty(),
        "disabled typewriter must not emit complete or advance: {actions:?}"
    );

    // 3. System `tree.set_reduced_motion(true)` reveals instantaneously even without the `reduced-motion` prop.
    let (mut tree, mut store, mut mounted, mut runtime) = mount_base(source);
    let root = mounted.root();
    tree.set_reduced_motion(true);
    let tw_id = control_id(&tree, &runtime, root, "tw");
    let tw_text = tree.find_by_key(root, "tw_text").unwrap();
    let tw_btn = tree.find_by_key(root, "tw_btn").unwrap();
    runtime.arm_typewriter(&tree, tw_id);
    runtime.advance(&mut tree, &mut store, 1, Duration::from_millis(16));
    assert_eq!(
        tree.text_style(tw_text).and_then(|s| s.visible_chars),
        None,
        "host tree.reduced_motion() must immediately reveal typewriter text"
    );
    let _ = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, tw_btn));
    send(
        &mut runtime,
        &mut tree,
        &mut store,
        root,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .actions;
    assert_eq!(
        actions.len(),
        1,
        "first Confirm under tree.reduced_motion() should advance directly: {actions:?}"
    );
}

#[test]
fn radial_trigger_requires_a_new_press_after_focus_or_pointer_handoff() {
    let source = r#"@fret(1)
        action chose(String)
        template Main {
            col {
                radial_menu { key: "wheel"; width: 200px; height: 200px; value: ""
                    on change(value) => {
                        if (value != null) { emit chose(value ?? "") }
                    }
                    box @part(item) { key: "east"; item-key: "east"; width: 30px; height: 30px }
                    box @part(item) { key: "west"; item-key: "west"; width: 30px; height: 30px }
                }
                button { key: "outside"; width: 100px; height: 28px }
            }
        }
    "#;
    for change_focus in [false, true] {
        let (mut tree, mut store, mut mount, mut runtime) = mount_base(source);
        let root = mount.root();
        let seat = SeatId::PRIMARY;
        let wheel = tree.find_by_key(root, "wheel").unwrap();
        let outside = tree.find_by_key(root, "outside").unwrap();
        let trigger = |value| InputEvent::GamepadAxis {
            seat,
            axis: GamepadAxis::R2,
            value,
        };
        let aim = InputEvent::GamepadAxis {
            seat,
            axis: GamepadAxis::RightStickX,
            value: 0.9,
        };
        assert!(tree.set_focus_for_seat(root, seat, wheel));
        send(&mut runtime, &mut tree, &mut store, root, aim.clone());
        send(&mut runtime, &mut tree, &mut store, root, trigger(0.9));
        if change_focus {
            assert!(tree.set_focus_for_seat(root, seat, outside));
            assert!(tree.set_focus_for_seat(root, seat, wheel));
        } else {
            send(
                &mut runtime,
                &mut tree,
                &mut store,
                root,
                InputEvent::PointerMove {
                    id: PointerId::Mouse,
                    point: [10.0, 10.0],
                    delta: [1.0, 0.0],
                },
            );
        }
        send(&mut runtime, &mut tree, &mut store, root, aim);
        assert!(
            tree.pseudo_state(tree.find_by_key(root, "east").unwrap())
                .contains(fret_core::PseudoState::SELECTED)
        );
        send(&mut runtime, &mut tree, &mut store, root, trigger(0.8));
        send(&mut runtime, &mut tree, &mut store, root, trigger(0.0));
        assert!(
            store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .actions
                .is_empty()
        );
        send(&mut runtime, &mut tree, &mut store, root, trigger(0.9));
        send(&mut runtime, &mut tree, &mut store, root, trigger(0.0));
        let actions = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions;
        assert!(
            matches!(&actions[..], [action] if matches!(action.action, UiAction::Trigger { .. })),
            "expected one confirmation after re-arming (focus handoff: {change_focus}), got {actions:?}"
        );
    }
}
