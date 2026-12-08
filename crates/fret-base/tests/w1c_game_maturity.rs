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
    let program = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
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

    // Release L2 trigger confirms currently aimed sector ("south").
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
