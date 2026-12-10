use std::sync::Arc;

use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, EventKind, GestureRegistration, GestureSpec,
    HapticKind, InputEvent, NodeKind, NodeStyle, OwnerStamp, PointerButton, PointerDispatchOptions,
    PointerId, PseudoState, SeatId, UiAction, UiTree, WakeDemand,
    input::{CueId, CueSpec, CueTrigger, PenDynamics, PenInput, PenPhase, PenSample, TouchAction},
    layout::{Length, Overflow, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue, frame::SurfaceFrameInput, parse_blueprint,
};

#[test]
fn mobile_environment_is_typed_reactive_and_surface_local() {
    let module = parse_blueprint(
        r#"@fret(1)
export component Main() {
    frame &inset(h: $env.keyboard_inset_bottom)
    text &device($env.pointer_coarse ? "coarse" : "fine")
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut tablet = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mut desktop = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let viewport = ViewportMetrics::new([500.0, 320.0]);
    let mut env = SurfaceEnvironment::new(viewport, 2.0, 2.0);
    store.set_surface_environment(&tree, desktop.root(), env);
    env.pointer_coarse = true;
    let mut text = TextLayoutCache::new();
    for (sample, expected) in [
        (0.0, 0.0),
        (56.0, 56.0),
        (152.0, 152.0),
        (560.0, 320.0),
        (f32::NAN, 0.0),
    ] {
        env.keyboard_inset_bottom = sample;
        store.set_surface_environment(&tree, tablet.root(), env);
        for (mount, height, device) in [
            (&mut desktop, 0.0, "fine"),
            (&mut tablet, expected, "coarse"),
        ] {
            let root = mount.root();
            mount.flush(&mut tree, &mut store).unwrap();
            SurfaceFrameInput::new(root, viewport, 2.0, 0.0).layout(&mut tree, &mut text);
            let children = tree.children(root);
            let path = store
                .surface_environment_path(tree.id(), root, "$env.keyboard-inset-bottom")
                .unwrap();
            assert_eq!(
                store.public_value(path),
                Some(&UiValue::Length(Length::Px(height)))
            );
            assert_eq!(tree.bounds(children[0]).unwrap().height, height);
            assert_eq!(tree.text_content(children[1]).unwrap().as_str(), device);
        }
    }
}

#[test]
fn mobile_keyboard_hint_names_reach_the_editor_configuration() {
    use fret_core::text::{EnterKeyHint, InputMode};
    use fret_data::patch::mount_blueprint;

    for (index, &mode) in InputMode::AUTHORED_NAMES.iter().enumerate() {
        let hint = EnterKeyHint::AUTHORED_NAMES[index % EnterKeyHint::AUTHORED_NAMES.len()];
        let source = format!(
            "@fret(1)\nexport component Main() {{ text_input &editor(input_mode: .{mode}, enter_key_hint: .{hint}) }}"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let module = parse_blueprint(&source).unwrap();
        let mount = mount_blueprint(&mut tree, &mut store, module, "Main", None).unwrap();
        let editor = mount.named_node("editor").unwrap();
        let config = tree.text_edit(editor).unwrap().config().unwrap();
        assert_eq!(config.input_mode.map(InputMode::as_str), Some(mode));
        assert_eq!(config.enter_key_hint.map(EnterKeyHint::as_str), Some(hint));
    }
    assert_eq!(InputMode::named("invalid"), None);
    assert_eq!(EnterKeyHint::named("invalid"), None);
}

#[test]
fn controller_cues_deliver_semantic_haptics() {
    for (name, expected) in [
        ("selection", HapticKind::Selection),
        ("success", HapticKind::Success),
        ("warning", HapticKind::Warning),
        ("error", HapticKind::Error),
    ] {
        let module = parse_blueprint(
            "@fret(1)\nexport component Main() { frame(w: 40px, h: 40px, hit: .opaque) }",
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        tree.set_cue_capacity(4);
        let mount = module
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let root = mount.root();
        let node = tree.children(root)[0];
        tree.set_click_action(node, Some(ActionId(1)));
        tree.set_cue(
            node,
            CueTrigger::Click,
            Some(CueSpec {
                cue: CueId(name.into()),
                haptic: expected,
                param: None,
            }),
        );
        SurfaceFrameInput::new(root, ViewportMetrics::new([100.0; 2]), 1.0, 0.0)
            .layout(&mut tree, &mut TextLayoutCache::new());
        let _ = tree.dispatch(root, press(PointerId::Mouse, [10.0; 2]), Default::default());
        let _ = tree.dispatch(
            root,
            release(PointerId::Mouse, [10.0; 2]),
            Default::default(),
        );
        let cues: Vec<_> = tree.drain_cues().map(|cue| cue.haptic).collect();
        assert_eq!(cues, [expected]);
    }
}

#[test]
fn pen_packets_publish_stylus_and_keep_their_distinct_change_source() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let device_path = store.path("input.device");
    let mut mount = parse_blueprint(
        r#"@fret(1)
extern readonly device: String = "input.device"
export component Main() { text(device) }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Main", Default::default())
    .unwrap();
    let root = mount.root();
    SurfaceFrameInput::new(root, ViewportMetrics::new([160.0; 2]), 1.0, 0.0)
        .layout(&mut tree, &mut TextLayoutCache::new());
    for (event, device, name) in [
        (
            press(PointerId::Touch(7), [10.0; 2]),
            ActiveInputDevice::Touch,
            "touch",
        ),
        (
            InputEvent::Pen(Arc::new(PenInput {
                id: 7,
                phase: PenPhase::Down(PointerButton::Primary),
                sample: PenSample {
                    point: [10.0; 2],
                    time_ns: 0,
                    dynamics: PenDynamics::default(),
                },
                coalesced: Arc::new([]),
            })),
            ActiveInputDevice::Stylus,
            "stylus",
        ),
    ] {
        let _ = tree.dispatch(root, event, Default::default());
        let reported = tree.active_input_device_for_seat(SeatId::PRIMARY);
        assert_eq!(reported, device);
        assert!(store.set(device_path, reported.as_str().into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.text_content(tree.children(root)[0]).unwrap().as_str(),
            name
        );
    }
    assert_eq!(PointerId::Pen(7).source(), ChangeSource::Pen);
}

#[test]
fn touch_scroll_and_palm_rejection_close_the_child_press_once() {
    for host_clock in [false, true] {
        let (mut tree, scroller, child) = scroll_fixture(TouchAction::PanY);
        let pointer = PointerId::Touch(7);
        let point = [20.0, 42.0];
        let base = 1_000_000_000;
        if host_clock {
            tree.sample_frame_time(base);
        } else {
            let _ = tree.advance_gestures(base);
        }
        let mut collect = |collector: &mut fret_core::GestureCollector<'_>| {
            let node = collector.target();
            collector
                .register(GestureRegistration {
                    owner: OwnerStamp {
                        node,
                        occupant: collector.tree().occupant_epoch(node).unwrap(),
                        registration_gen: 1,
                    },
                    spec: GestureSpec::Hold {
                        min_duration_ms: 1000,
                    },
                    depth: 0,
                    immediate: false,
                    strict_tap: false,
                })
                .unwrap();
        };
        let _ = tree.dispatch_with_pointer_options(
            scroller,
            press(pointer, point),
            Default::default(),
            PointerDispatchOptions {
                collect_gestures: Some(&mut collect),
                ..Default::default()
            },
        );
        assert!(!tree.pseudo_state(child).contains(PseudoState::ACTIVE));
        assert_eq!(
            tree.surface_wake_demand(scroller, base).demand,
            WakeDemand::OneShotDeadline {
                deadline_ns: base + 60_000_000
            }
        );
        for (elapsed, highlighted) in [(59_999_999, false), (60_000_000, true)] {
            if host_clock {
                tree.sample_frame_time(base + elapsed);
            }
            let _ = tree.advance_gestures(if host_clock { elapsed } else { base + elapsed });
            assert_eq!(
                tree.pseudo_state(child).contains(PseudoState::ACTIVE),
                highlighted
            );
        }
        let movement = InputEvent::PointerMove {
            id: pointer,
            point: [20.0, 8.0],
            delta: [0.0, -34.0],
        };
        let _ = tree.dispatch(scroller, movement, Default::default());
        assert_eq!(tree.pointer_capture(pointer).unwrap().target, scroller);
        assert!(tree.scroll_offset(scroller)[1] > 0.0);
        assert!(!tree.pseudo_state(child).contains(PseudoState::ACTIVE));
        assert_eq!(actions_from(&mut tree, child), [ActionId(2)]);
        let cancel = InputEvent::PointerCancel { id: pointer };
        let _ = tree.dispatch(scroller, cancel.clone(), Default::default());
        let _ = tree.dispatch(scroller, release(pointer, point), Default::default());
        assert!(tree.pointer_capture(pointer).is_none());
        assert!(actions_from(&mut tree, child).is_empty());

        let point = [20.0, 30.0];
        let _ = tree.dispatch(scroller, press(pointer, point), Default::default());
        let _ = tree.dispatch(scroller, cancel, Default::default());
        let _ = tree.dispatch(scroller, release(pointer, point), Default::default());
        assert!(tree.pointer_capture(pointer).is_none());
        assert!(!tree.has_pending_touch_highlight());
        assert_eq!(actions_from(&mut tree, child), [ActionId(2)]);
    }
}

#[test]
fn touch_action_restricts_finger_pan_without_capturing_stylus() {
    for (policy, delta, expected) in [
        (TouchAction::None, [-30.0, -20.0], [false, false]),
        (TouchAction::None, [-20.0, -30.0], [false, false]),
        (TouchAction::PanX, [-30.0, -20.0], [true, false]),
        (TouchAction::PanX, [-20.0, -30.0], [false, false]),
        (TouchAction::PanY, [-30.0, -20.0], [false, false]),
        (TouchAction::PanY, [-20.0, -30.0], [false, true]),
        (TouchAction::Manipulation, [-30.0, -20.0], [true, true]),
        (TouchAction::Manipulation, [-20.0, -30.0], [true, true]),
    ] {
        let (mut tree, scroller, _) = scroll_fixture(policy);
        let start = [40.0; 2];
        let move_to = [start[0] + delta[0], start[1] + delta[1]];
        for pointer in [PointerId::Pen(7), PointerId::Touch(7)] {
            let _ = tree.dispatch(scroller, press(pointer, start), Default::default());
            let moved = InputEvent::PointerMove {
                id: pointer,
                point: move_to,
                delta,
            };
            let _ = tree.dispatch(scroller, moved, Default::default());
            assert_eq!(
                tree.scroll_offset(scroller).map(|offset| offset > 0.0),
                if matches!(pointer, PointerId::Touch(_)) {
                    expected
                } else {
                    [false; 2]
                },
                "{policy:?} {delta:?} {pointer:?}"
            );
            let _ = tree.dispatch(
                scroller,
                InputEvent::PointerCancel { id: pointer },
                Default::default(),
            );
        }
    }
}

#[test]
fn quick_touch_tap_keeps_its_click_and_retires_the_highlight_deadline() {
    let (mut tree, scroller, child) = scroll_fixture(TouchAction::Auto);
    let pointer = PointerId::Touch(7);
    let point = [20.0, 40.0];
    let _ = tree.dispatch(scroller, press(pointer, point), Default::default());
    assert!(tree.has_pending_touch_highlight());
    let _ = tree.advance_gestures(15_000_000);
    assert!(!tree.pseudo_state(child).contains(PseudoState::ACTIVE));
    let _ = tree.dispatch(scroller, release(pointer, point), Default::default());
    assert_eq!(actions_from(&mut tree, child), [ActionId(1)]);
    assert!(!tree.has_pending_touch_highlight());
    let _ = tree.advance_gestures(60_000_000);
    assert!(!tree.pseudo_state(child).contains(PseudoState::ACTIVE));
}

fn scroll_fixture(policy: TouchAction) -> (UiTree, fret_core::NodeId, fret_core::NodeId) {
    let mut tree = UiTree::new();
    let scroller = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            style.overflow_x = Overflow::Scroll;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let child = tree
        .spawn_child(
            scroller,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(240.0);
                style.height = Length::Px(240.0);
                style.flex_shrink = 0.0;
                style.touch_action = policy;
            }),
        )
        .unwrap();
    tree.set_event_actions(
        child,
        &[
            (EventKind::Click, ActionId(1)),
            (EventKind::Cancel, ActionId(2)),
        ],
    );
    SurfaceFrameInput::new(scroller, ViewportMetrics::new([100.0; 2]), 1.0, 0.0)
        .layout(&mut tree, &mut TextLayoutCache::new());
    (tree, scroller, child)
}

fn press(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerDown {
        id,
        button: PointerButton::Primary,
        point,
    }
}

fn release(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerUp {
        id,
        button: PointerButton::Primary,
        point,
    }
}

fn actions_from(tree: &mut UiTree, node: fret_core::NodeId) -> Vec<ActionId> {
    tree.drain_actions()
        .filter_map(|action| match action {
            UiAction::Trigger { source, action, .. } if source == node => Some(action),
            _ => None,
        })
        .collect()
}
