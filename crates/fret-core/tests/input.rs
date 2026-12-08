use fret_core::EventKind;
use fret_core::behaviors::{Layer, LayerKind};
use fret_core::input::{
    ContextTag, CueId, CueSpec, CueTrigger, CursorIcon, HapticKind, KeyBinding, KeyChord, KeyCode,
    KeyStroke, Modifiers, PointerCapture, PointerPhase,
};
use fret_core::{
    ActionId, ActionInterner, ActiveInputDevice, ChangeSource, CommitPolicy, EditPhase, InputEvent,
    NavDirection, NodeId, NodeKind, NodeStyle, PathId, PointerButton, PointerFilter, PointerId,
    PseudoState, Ray3, Transform2d, UiAction, UiTree, WorldUiHit, WorldUiQuad, WriteBinding,
};
use fret_render::{Rect, TextureId};

#[test]
fn engine_only_pointer_branch_never_receives_authored_input() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 120.0, 60.0))
        .unwrap();
    let engine = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    let ui = child(&mut tree, root, Rect::new(60.0, 0.0, 60.0, 60.0));
    tree.set_event_actions(
        engine,
        &[
            (EventKind::PointerDown, ActionId(1)),
            (EventKind::Click, ActionId(2)),
            (EventKind::Wheel, ActionId(3)),
        ],
    );
    tree.set_active_stack_scope(engine, Some(fret_core::InputRoutePolicy::EngineOnly));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([10.0, 0.0]).at(PointerId::Mouse, [80.0, 12.0]),
        Default::default(),
    );
    assert!(tree.pseudo_state(ui).contains(PseudoState::HOVERED));
    for phase in [
        PointerPhase::Move([-68.0, 0.0]),
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
        PointerPhase::Down(PointerButton::Secondary),
        PointerPhase::Up(PointerButton::Secondary),
        PointerPhase::Down(PointerButton::Middle),
        PointerPhase::Up(PointerButton::Middle),
        PointerPhase::Wheel([0.0, 10.0], Modifiers::default()),
    ] {
        let response = tree.dispatch(
            root,
            phase.at(PointerId::Mouse, [12.0; 2]),
            Default::default(),
        );
        assert!(!response.consumed, "{phase:?}");
        assert_eq!(
            response.verdict,
            fret_core::InputRoutingVerdict::PassToEngine
        );
        assert!(tree.pending_actions().is_empty(), "{phase:?}");
        assert!(!tree.pseudo_state(ui).contains(PseudoState::HOVERED));
    }
}

#[test]
fn engine_only_keyboard_bypasses_capture_and_controls() {
    use fret_core::input::ControlKeys;
    use fret_core::{CaptureIntercept, CaptureRule, FocusMode, InputRoutePolicy, RoutingVerdict};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    assert!(tree.set_focus_in(root, target));
    tree.set_control_keys(target, ControlKeys::SPACE);
    let space = KeyStroke::logical(KeyCode::Space, Default::default());
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: space.clone(),
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.begin_control_space_press(root, target, &space));
    tree.set_capture_rules(
        root,
        &[CaptureRule {
            events: CaptureIntercept::KEY,
            action: Some(ActionId(1)),
            stop: true,
        }],
    );
    tree.set_event_actions(target, &[(EventKind::KeyDown, ActionId(2))]);
    tree.set_active_stack_scope(target, Some(InputRoutePolicy::EngineOnly));
    assert!(!tree.control_space_pressed(target));
    let release = tree.dispatch(
        root,
        InputEvent::KeyUp { stroke: space },
        Default::default(),
    );
    assert_eq!(release.verdict, RoutingVerdict::CleanupOnly);
    assert!(release.consumed);
    assert!(!tree.control_space_pressed(target));
    assert_eq!(tree.input_control_key(), None);
    let stroke = KeyStroke::logical(KeyCode::Function(2), Default::default());
    for event in [
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        },
        InputEvent::KeyUp { stroke },
    ] {
        let response = tree.dispatch(root, event, Default::default());
        assert_eq!(response.verdict, RoutingVerdict::PassToEngine);
        assert!(!response.consumed);
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(tree.focused(), Some(target));
}

#[test]
fn ui_only_wheel_is_consumed_with_or_without_a_hit() {
    use fret_core::{InputRoutePolicy, RoutingVerdict, ScrollPhase, UiScalePolicy, UiScaleSnap};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    let empty = [90.0, 20.0];
    assert!(tree.hit_test(root, empty).is_none());
    tree.set_active_stack_scope(root, Some(InputRoutePolicy::UiOnly));
    for (point, hit) in [([10.0; 2], Some(target)), (empty, None)] {
        let response = tree.dispatch(
            root,
            PointerPhase::Wheel([0.0, 12.0], Modifiers::default()).at(PointerId::Mouse, point),
            Default::default(),
        );
        assert_eq!(response.target, hit);
        assert!(response.consumed);
        assert_eq!(response.verdict, RoutingVerdict::ConsumedByUi);
        for phase in [ScrollPhase::Started, ScrollPhase::Moved, ScrollPhase::Ended] {
            let response = tree.dispatch(
                root,
                PointerPhase::TrackpadScroll([0.0; 2], Modifiers::default(), phase)
                    .at(PointerId::Mouse, point),
                Default::default(),
            );
            assert!(response.consumed);
            assert_eq!(response.verdict, RoutingVerdict::ConsumedByUi);
        }
    }
    let mapping = UiScalePolicy::ContainAspect {
        reference: [100.0, 60.0],
    }
    .resolve(
        [100.0; 2],
        1.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    let response = tree.dispatch_mapped_surface_pointer(
        root,
        mapping,
        PointerPhase::Wheel([0.0, 12.0], Modifiers::default()).at(PointerId::Mouse, [10.0; 2]),
        Default::default(),
    );
    assert_eq!(response.verdict, RoutingVerdict::PassToEngine);
    assert!(!response.consumed);
    tree.set_active_stack_scope(root, Some(InputRoutePolicy::UiThenEngine));
    let response = tree.dispatch(
        root,
        PointerPhase::Wheel([0.0, 12.0], Modifiers::default()).at(PointerId::Mouse, [10.0; 2]),
        Default::default(),
    );
    assert!(!response.consumed);
}

#[test]
fn switching_policy_cancels_one_stationary_physical_gesture() {
    use fret_core::{
        GestureSpec, InputDeviceId, InputRoutePolicy, OwnerStamp, PointerDispatchOptions,
        SequencePhase,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    let second = child(&mut tree, root, Rect::new(70.0, 0.0, 60.0, 60.0));
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    tree.set_event_actions(first, &[(EventKind::Cancel, ActionId(1))]);
    tree.set_event_actions(second, &[(EventKind::Cancel, ActionId(2))]);
    let send = |tree: &mut UiTree, device, point, phase: PointerPhase| {
        tree.dispatch_with_pointer_options(
            root,
            phase.at(pointer, point),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        )
    };
    let left = InputDeviceId(1);
    let right = InputDeviceId(2);
    let [blocked, allowed] =
        [(left, first, [10.0; 2]), (right, second, [80.0, 10.0])].map(|(device, target, point)| {
            assert!(send(&mut tree, device, point, PointerPhase::Down(button)).consumed);
            let gesture = tree
                .pointer_gesture_for_device(root, device, pointer, button)
                .unwrap();
            let owner = OwnerStamp {
                node: target,
                occupant: tree.occupant_epoch(target).unwrap(),
                registration_gen: 1,
            };
            tree.register_control_gesture_candidate(
                gesture,
                owner,
                GestureSpec::FreeDrag { slop: 6.0 },
                false,
            )
            .unwrap();
            let _ = send(
                &mut tree,
                device,
                [point[0] + 15.0, point[1]],
                PointerPhase::Move([15.0, 0.0]),
            );
            assert_eq!(
                tree.gesture_arena().sequence(gesture).unwrap().phase,
                SequencePhase::Won
            );
            gesture
        });
    let _ = tree.drain_actions().count();
    tree.set_active_stack_scope(first, Some(InputRoutePolicy::EngineOnly));
    assert_eq!(
        tree.gesture_arena().sequence(blocked).unwrap().phase,
        SequencePhase::Cancelled
    );
    assert_eq!(
        tree.gesture_arena().sequence(allowed).unwrap().phase,
        SequencePhase::Won
    );
    assert!(tree.pointer_capture_for_device(left, pointer).is_none());
    assert!(tree.pointer_capture_for_device(right, pointer).is_some());
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { source, action: ActionId(1), .. }] if *source == first
        )
    );
    assert!(send(&mut tree, left, [25.0, 10.0], PointerPhase::Up(button)).consumed);
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn engine_only_keyed_wheel_phases_pass_through_until_ui_owns_a_source() {
    use fret_core::{
        InputDeviceId, InputRoutePolicy, InputRoutingVerdict, PhysicalSequenceId, ScrollPhase,
        ScrollSample, ScrollSourceId,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    tree.set_event_actions(target, &[(EventKind::Wheel, ActionId(1))]);
    tree.set_active_stack_scope(target, Some(InputRoutePolicy::EngineOnly));
    let source = ScrollSourceId {
        device: InputDeviceId(12),
        pointer: PointerId::Mouse,
        sequence: PhysicalSequenceId(3),
    };
    let send = |tree: &mut UiTree, phase, delta| {
        tree.dispatch_scroll_sample(
            root,
            ScrollSample {
                source,
                phase,
                delta,
                point: [10.0; 2],
                time_ns: 1,
            },
        )
    };
    for delta in [[0.0; 2], [0.0, 12.0]] {
        for phase in [ScrollPhase::Started, ScrollPhase::Moved, ScrollPhase::Ended] {
            let response = send(&mut tree, phase, delta);
            assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
            assert!(!response.consumed);
            assert!(tree.scroll_session_state(root, source).is_none());
        }
    }
    assert!(tree.pending_actions().is_empty());

    tree.set_active_stack_scope(target, None);
    let _ = send(&mut tree, ScrollPhase::Started, [0.0; 2]);
    assert!(tree.scroll_session_state(root, source).is_some());
    tree.set_active_stack_scope(target, Some(InputRoutePolicy::EngineOnly));
    assert_eq!(
        tree.scroll_session_state(root, source),
        Some(fret_core::ScrollSessionState::RetiredTail)
    );
    let cancelled = send(&mut tree, ScrollPhase::Moved, [0.0, 12.0]);
    assert_eq!(cancelled.verdict, InputRoutingVerdict::CleanupOnly);
    assert!(cancelled.consumed);
    assert!(send(&mut tree, ScrollPhase::Cancelled, [0.0; 2]).consumed);
    assert!(tree.scroll_session_state(root, source).is_none());
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn routing_verdicts_and_cleanup_belong_to_individual_events() {
    use fret_core::{
        FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, InputRoutePolicy, RoutingVerdict,
        TreeId,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Log(Mutex<Vec<RoutingVerdict>>);
    impl FrameDiagnosticSink for Log {
        fn on_stage_boundary(
            &self,
            _: TreeId,
            _: u64,
            stage: FrameStage,
            records: &[FrameDiagnosticRecord],
        ) {
            assert_eq!(stage, FrameStage::InputArbitration);
            self.0
                .lock()
                .unwrap()
                .extend(records.iter().filter_map(|record| match *record {
                    FrameDiagnosticRecord::RoutingVerdict { verdict, .. } => Some(verdict),
                    _ => None,
                }));
        }
    }
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    tree.set_click_action(target, Some(ActionId(1)));
    let log = Arc::new(Log::default());
    tree.set_diagnostic_sink(Some(log.clone()));
    let point = [10.0; 2];
    let mouse = PointerId::Mouse;
    let button = PointerButton::Primary;
    let middle_down = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Middle).at(mouse, point),
        Default::default(),
    );
    let middle_up = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Middle).at(mouse, point),
        Default::default(),
    );
    assert_eq!(tree.take_middle_click(root, mouse), Some(target));
    let leave = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: mouse },
        Default::default(),
    );
    for response in [middle_down, middle_up, leave] {
        assert_eq!(response.verdict, RoutingVerdict::ControlDefault);
        assert!(!response.consumed);
    }
    let down = tree.dispatch(
        root,
        PointerPhase::Down(button).at(mouse, point),
        Default::default(),
    );
    assert_eq!(down.verdict, RoutingVerdict::ConsumedByUi);
    assert!(tree.pointer_capture(mouse).is_some());
    tree.set_active_stack_scope(target, Some(InputRoutePolicy::EngineOnly));
    let release = tree.dispatch(
        root,
        PointerPhase::Up(button).at(mouse, point),
        Default::default(),
    );
    assert_eq!(release.verdict, RoutingVerdict::CleanupOnly);
    assert!(release.consumed);
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.pending_actions().is_empty());
    let wheel = tree.dispatch(
        root,
        PointerPhase::TrackpadScroll(
            [0.0, 12.0],
            Modifiers::default(),
            fret_core::ScrollPhase::Started,
        )
        .at(mouse, point),
        Default::default(),
    );
    assert_eq!(wheel.verdict, RoutingVerdict::PassToEngine);
    assert!(!wheel.consumed);
    assert!(log.0.lock().unwrap().is_empty());
    tree.flush_diagnostics(4, FrameStage::InputArbitration);
    assert_eq!(
        *log.0.lock().unwrap(),
        [
            middle_down.verdict,
            middle_up.verdict,
            leave.verdict,
            down.verdict,
            release.verdict,
            wheel.verdict,
        ]
    );
}

#[test]
fn physical_mice_keep_independent_clicks_and_interruption() {
    use fret_core::{InputDeviceId, PointerDispatchOptions};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 60.0));
    tree.set_event_actions(target, &[(EventKind::DoubleClick, ActionId(1))]);
    let send = |tree: &mut UiTree, device, phase: PointerPhase| {
        tree.dispatch_with_pointer_options(
            root,
            phase.at(PointerId::Mouse, [10.0; 2]),
            Default::default(),
            PointerDispatchOptions {
                device: Some(InputDeviceId(device)),
                ..Default::default()
            },
        )
    };
    let button = PointerButton::Primary;
    for (device, phase) in [
        (11, PointerPhase::Down(button)),
        (22, PointerPhase::Down(button)),
        (11, PointerPhase::Up(button)),
        (22, PointerPhase::Up(button)),
    ] {
        assert!(send(&mut tree, device, phase).consumed);
    }
    assert!(tree.pending_actions().is_empty());
    for phase in [
        PointerPhase::Down(PointerButton::Secondary),
        PointerPhase::Up(PointerButton::Secondary),
    ] {
        let _ = send(&mut tree, 22, phase);
    }
    for (device, phase) in [
        (22, PointerPhase::Down(button)),
        (22, PointerPhase::Up(button)),
        (11, PointerPhase::Down(button)),
        (11, PointerPhase::Up(button)),
    ] {
        assert!(send(&mut tree, device, phase).consumed);
    }
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger { action: ActionId(1), source, .. }] if *source == target
    ));
}

#[test]
fn ray_plane_projects_3d_ray_into_ui_pixels() {
    let quad = WorldUiQuad {
        origin: [0.0, 0.0, -2.0],
        right: [1.0, 0.0, 0.0],
        down: [0.0, -1.0, 0.0],
        width_px: 400.0,
        height_px: 200.0,
        pixels_per_unit: 100.0,
    };
    let hit = quad.pick(
        Ray3 {
            origin: [0.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        None,
    );
    assert_eq!(
        hit,
        Some(WorldUiHit {
            x: 200.0,
            y: 100.0,
            distance: 2.0,
            front_facing: true
        })
    );
    let back = quad
        .pick(
            Ray3 {
                origin: [0.0, 0.0, -4.0],
                dir: [0.0, 0.0, 2.0],
            },
            None,
        )
        .unwrap();
    assert_eq!((back.distance, back.front_facing), (1.0, false));

    let miss = quad.pick(
        Ray3 {
            origin: [5.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        None,
    );
    assert_eq!(miss, None);
}

#[test]
fn action_names_have_stable_identifiers() {
    let mut actions = ActionInterner::default();
    let open = actions.intern("menu.open");
    assert_ne!(open, actions.intern("menu.close"));
    assert_eq!(actions.intern("menu.open"), open);
    assert_eq!(actions.resolve(open), Some("menu.open"));
    assert_eq!(actions.resolve(ActionId(u32::MAX)), None);
}

#[test]
fn removing_the_last_dispatched_root_leaves_new_editors_interactive() {
    let mut tree = UiTree::new();
    let old = tree.spawn(NodeKind::Box, NodeStyle::default());
    let _ = tree.dispatch(
        old,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert!(tree.remove_subtree(old));

    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.set_focus(Some(editor));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.is_text_editing(editor));
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    assert!(tree.paste_text(root, " recovered", ChangeSource::Keyboard));
    assert_eq!(
        tree.kind(editor),
        Some(&NodeKind::Text("draft recovered".into()))
    );
}

#[test]
fn a_modal_with_a_nested_focus_trap_owns_the_keyboard_and_restores_focus() {
    use fret_core::behaviors::FocusScope;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let before = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trap = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(modal, trap).unwrap();
    let button = child(&mut tree, trap, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    tree.set_focus(Some(before));
    for kind in [LayerKind::Modal, LayerKind::Menu] {
        tree.open_layer(
            root,
            Layer::new(modal, kind).with(|layer| {
                layer.anchor = Some(before);
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();
        assert_eq!(tree.focused(), Some(button));
        assert!(tree.wants_keyboard(root));
        assert!(tree.close_layer(modal));
        assert_eq!(tree.focused(), Some(before));
        assert!(!tree.wants_keyboard(root));
    }
}

#[test]
fn detaching_a_branch_retires_layers_inside_it_and_respects_anchor_policy() {
    for hide_when_detached in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
        let attached = tree.spawn(NodeKind::Box, NodeStyle::default());
        let anchored = tree.spawn(NodeKind::Box, NodeStyle::default());
        let anchor = child(&mut tree, branch, Rect::new(0.0, 0.0, 10.0, 10.0));
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0))
            .unwrap();
        tree.append_child(root, branch).unwrap();
        tree.append_child(branch, attached).unwrap();
        for (layer, anchor) in [(attached, None), (anchored, Some(anchor))] {
            tree.open_layer(
                root,
                Layer::new(layer, LayerKind::Popover).with(|layer| {
                    layer.anchor = anchor;
                    layer.hide_when_detached = hide_when_detached;
                }),
            )
            .unwrap();
        }
        assert_eq!(tree.layers().paint_order().count(), 2);
        tree.detach_subtree(branch).unwrap();
        assert_eq!(tree.parent(branch), None);
        assert_eq!(tree.parent(attached), Some(branch));
        assert!(!tree.layers().contains(attached));
        assert_eq!(
            tree.layer_surface(anchored),
            (!hide_when_detached).then_some(root)
        );
    }
}

fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    tree.append_child(parent, id).unwrap();
    id
}

fn down(id: PointerId, x: f32, y: f32) -> InputEvent {
    InputEvent::PointerDown {
        id,
        button: PointerButton::Primary,
        point: [x, y],
    }
}

fn up(id: PointerId, x: f32, y: f32) -> InputEvent {
    InputEvent::PointerUp {
        id,
        button: PointerButton::Primary,
        point: [x, y],
    }
}

#[test]
fn touch_cooldown_filters_only_explicitly_emulated_samples() {
    use fret_core::{ActionId, ChangeSource, InputOrigin, UiAction};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 28.0, 28.0));
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 80.0, 80.0))
        .unwrap();
    tree.set_click_action(target, Some(ActionId(1)));
    let touch = PointerId::Touch(1);
    for event in [down(touch, 10.0, 10.0), up(touch, 10.0, 10.0)] {
        assert!(tree.dispatch(root, event, Default::default()).consumed);
    }
    let _ = tree.drain_actions().count();
    let pen = PointerId::Pen(4);
    for (id, origin, expected) in [
        (PointerId::Mouse, InputOrigin::TouchEmulated, None),
        (
            PointerId::Mouse,
            InputOrigin::Real,
            Some(ChangeSource::Mouse),
        ),
        (pen, InputOrigin::Real, Some(ChangeSource::Pen)),
        (
            PointerId::Mouse,
            InputOrigin::Programmatic,
            Some(ChangeSource::Mouse),
        ),
    ] {
        for event in [down(id, 10.0, 10.0), up(id, 10.0, 10.0)] {
            let response = tree.dispatch(root, event.with_origin(origin), Default::default());
            assert_eq!(response.suppressed, expected.is_none());
        }
        let actual = tree.drain_actions().find_map(|action| match action {
            UiAction::Trigger { source_kind, .. } => Some(source_kind),
            _ => None,
        });
        assert_eq!(actual, expected);
    }
}

#[test]
fn suppressed_mouse_input_clears_the_previous_keymap_claim() {
    use fret_core::InputOrigin;
    use fret_render::SurfaceMapping;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let bounds = Rect::new(0.0, 0.0, 80.0, 80.0);
    tree.node_mut(root).unwrap().set_bounds(bounds).unwrap();
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(character("k")),
        context: None,
        action: ActionId(1),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
        route: Default::default(),
    });
    let touch = PointerId::Touch(1);
    for event in [down(touch, 10.0, 10.0), up(touch, 10.0, 10.0)] {
        let _ = tree.dispatch(root, event, Default::default());
    }
    let mapping = SurfaceMapping::new([80.0, 80.0], bounds, 1.0, 1.0, [0.0; 4]);
    for entry in ["dispatch", "surface", "mapped", "letterbox"] {
        let _ = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: character("k"),
                repeat: false,
            },
            Default::default(),
        );
        assert!(tree.input_keymap_claimed());
        let sample = down(PointerId::Mouse, 10.0, 10.0).with_origin(InputOrigin::TouchEmulated);
        let response = match entry {
            "dispatch" => tree.dispatch(root, sample, Default::default()),
            "surface" => tree.dispatch_surface_pointer(root, sample, Default::default()),
            "mapped" => {
                tree.dispatch_mapped_surface_pointer(root, mapping, sample, Default::default())
            }
            _ => tree.dispatch_mapped_surface_pointer(
                root,
                mapping,
                down(PointerId::Mouse, 81.0, 10.0),
                Default::default(),
            ),
        };
        assert_eq!(response.suppressed, entry != "letterbox");
        assert!(!tree.input_keymap_claimed(), "after {entry}");
    }
}

#[test]
fn admitted_emulated_press_keeps_its_release_or_cancel_after_a_touch() {
    use fret_core::{InputOrigin, input::PointerPhase};

    for cancel in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let target = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
        tree.set_click_action(target, Some(ActionId(1)));
        let mouse = PointerId::Mouse;
        let dispatch = |tree: &mut UiTree, event: InputEvent| {
            tree.dispatch(
                root,
                event.with_origin(InputOrigin::TouchEmulated),
                Default::default(),
            )
        };
        let pressed = dispatch(&mut tree, down(mouse, 5.0, 5.0));
        assert_eq!(pressed.target, Some(target));
        let _ = tree.dispatch(
            root,
            down(PointerId::Touch(1), 5.0, 5.0),
            Default::default(),
        );
        let motion = PointerPhase::Move([1.0, 0.0]).at(mouse, [6.0, 5.0]);
        assert!(!dispatch(&mut tree, motion).suppressed);
        let terminal = if cancel {
            InputEvent::PointerCancel { id: mouse }
        } else {
            up(mouse, 6.0, 5.0)
        };
        let response = dispatch(&mut tree, terminal);
        assert!(response.consumed && !response.suppressed);
        assert!(tree.pointer_capture(mouse).is_none());
        assert_eq!(tree.drain_actions().count(), usize::from(!cancel));
        assert!(dispatch(&mut tree, down(mouse, 5.0, 5.0)).suppressed);
    }
}

#[test]
fn suppressed_emulated_gesture_settles_even_when_released_in_a_letterbox_bar() {
    use fret_core::{InputOrigin, UiScalePolicy, UiScaleSnap};

    let mapping = UiScalePolicy::ContainAspect {
        reference: [80.0, 40.0],
    }
    .resolve(
        [80.0, 80.0],
        1.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.set_click_action(target, Some(ActionId(1)));
    let mouse = PointerId::Mouse;
    let dispatch = |tree: &mut UiTree, event: InputEvent| {
        tree.dispatch_mapped_surface_pointer(
            root,
            mapping,
            event.with_origin(InputOrigin::TouchEmulated),
            Default::default(),
        )
    };
    let _ = tree.dispatch_mapped_surface_pointer(
        root,
        mapping,
        down(PointerId::Touch(1), 5.0, 25.0),
        Default::default(),
    );
    assert!(dispatch(&mut tree, down(mouse, 5.0, 25.0)).suppressed);
    let _ = tree.tick_caret(1.0);
    assert!(dispatch(&mut tree, up(mouse, 5.0, 10.0)).suppressed);
    let pressed = dispatch(&mut tree, down(mouse, 5.0, 25.0));
    assert_eq!(pressed.target, Some(target));
    let released = dispatch(&mut tree, up(mouse, 5.0, 10.0));
    assert!(released.consumed && !released.suppressed);
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn ime_confirmation_is_scoped_to_each_composition_even_with_an_older_key_held() {
    for release_old_key_first in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Text("".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        );
        tree.set_text_input(root, Some(Default::default()));
        assert!(tree.set_focus_in(root, root));
        let preedit = |text: &str| InputEvent::ImePreedit {
            text: text.into(),
            selection_utf16: None,
        };
        let dispatch = |tree: &mut UiTree, event| tree.dispatch(root, event, Default::default());
        let escape = KeyStroke::logical(KeyCode::Escape, Default::default());
        let enter = KeyStroke::logical(KeyCode::Enter, Default::default());
        let key_down = |stroke, repeat| InputEvent::KeyDown { stroke, repeat };
        assert!(dispatch(&mut tree, preedit("first")).consumed);
        assert!(dispatch(&mut tree, key_down(escape.clone(), false)).ime_owned);
        assert!(dispatch(&mut tree, preedit("second")).consumed);
        assert!(dispatch(&mut tree, key_down(escape.clone(), true)).ime_owned);
        assert!(tree.marked_range_utf16(root).is_some());
        if release_old_key_first {
            assert!(dispatch(&mut tree, preedit("")).consumed);
        }
        assert!(dispatch(&mut tree, InputEvent::TextCommit("次".into())).consumed);
        let old_key = if release_old_key_first {
            InputEvent::KeyUp { stroke: escape }
        } else {
            key_down(escape, true)
        };
        assert!(dispatch(&mut tree, old_key).ime_owned);
        let confirm = key_down(enter.clone(), false);
        assert!(tree.ime_owns_input(root, &confirm));
        assert!(dispatch(&mut tree, confirm).ime_owned);
        assert!(dispatch(&mut tree, key_down(enter.clone(), true)).ime_owned);
        let release = InputEvent::KeyUp {
            stroke: enter.clone(),
        };
        assert!(dispatch(&mut tree, release).ime_owned);
        assert!(!dispatch(&mut tree, key_down(enter, false)).ime_owned);
    }
}

#[test]
fn trailing_ime_enter_crosses_frames_but_leaves_the_next_press_to_the_editor() {
    for key in [KeyCode::Enter, KeyCode::NumpadEnter] {
        for clear_preedit_first in [false, true] {
            let mut tree = UiTree::new();
            let editor = tree.spawn(
                NodeKind::Text("".into()),
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            );
            tree.set_text_input(editor, Some(Default::default()));
            assert!(tree.set_focus_in(editor, editor));
            let dispatch =
                |tree: &mut UiTree, event| tree.dispatch(editor, event, Default::default());
            let preedit = |text: &str| InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16: None,
            };
            assert!(dispatch(&mut tree, preedit("に")).consumed);
            if clear_preedit_first {
                assert!(dispatch(&mut tree, preedit("")).consumed);
                let _ = tree.tick_animations(0.016);
            }
            assert!(dispatch(&mut tree, InputEvent::TextCommit("日本".into())).consumed);
            let _ = tree.tick_animations(0.016);
            let _ = tree.tick_animations(0.016);

            let stroke = KeyStroke::logical(key.clone(), Default::default());
            let press = InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            };
            assert!(tree.ime_owns_input(editor, &press));
            let response = dispatch(&mut tree, press.clone());
            assert!(response.consumed && response.ime_owned);
            assert!(tree.is_text_editing(editor));
            assert_eq!(tree.text_edit(editor).unwrap().draft(), "日本");

            let _ = tree.tick_caret(0.2);
            assert!(
                dispatch(
                    &mut tree,
                    InputEvent::KeyDown {
                        stroke: stroke.clone(),
                        repeat: true
                    }
                )
                .ime_owned
            );
            assert!(dispatch(&mut tree, InputEvent::KeyUp { stroke }).ime_owned);
            assert!(!dispatch(&mut tree, press).ime_owned);
            assert!(!tree.is_text_editing(editor));
        }
    }
}

#[test]
fn trailing_ime_enter_expires_or_is_invalidated_by_a_new_focus_session() {
    for focus_changed in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editor = tree
            .spawn_child(
                root,
                NodeKind::Text("".into()),
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            )
            .unwrap();
        tree.set_text_input(editor, Some(Default::default()));
        assert!(tree.set_focus_in(root, editor));
        let dispatch = |tree: &mut UiTree, event| tree.dispatch(root, event, Default::default());
        assert!(
            dispatch(
                &mut tree,
                InputEvent::ImePreedit {
                    text: "に".into(),
                    selection_utf16: None,
                }
            )
            .consumed
        );
        assert!(dispatch(&mut tree, InputEvent::TextCommit("日本".into())).consumed);
        let _ = tree.tick_animations(0.016);
        if focus_changed {
            tree.set_focus(None);
            assert!(tree.set_focus_in(root, editor));
        } else {
            let _ = tree.tick_caret(0.121);
        }
        let press = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        };
        assert!(!tree.ime_owns_input(root, &press));
        assert!(!dispatch(&mut tree, press).ime_owned);
    }
}

#[test]
fn capture_release_cancel_and_removal_never_leak_a_click() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let a = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let b = child(&mut tree, root, Rect::new(30.0, 0.0, 20.0, 20.0));
    let mouse = PointerId::Mouse;
    let touch = PointerId::Touch(7);
    tree.set_click_action(a, Some(ActionId(1)));
    tree.set_click_action(b, Some(ActionId(2)));
    tree.set_write_bindings(
        a,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(8),
                commit: CommitPolicy::Change,
            },
        )],
    );

    assert_eq!(
        tree.dispatch(root, down(mouse, 5.0, 5.0), Default::default())
            .target,
        Some(a)
    );
    assert_eq!(
        tree.dispatch(root, down(touch, 35.0, 5.0), Default::default())
            .target,
        Some(b)
    );
    assert_eq!(tree.pointer_capture(mouse).unwrap().target, a);
    let released = tree.dispatch(root, up(mouse, 500.0, 5.0), Default::default());
    assert!(released.consumed);
    assert_eq!(released.target, Some(a));
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.drain_actions().next().is_none());
    assert!(tree.pseudo_state(b).contains(PseudoState::ACTIVE));
    let _ = tree.dispatch(
        root,
        InputEvent::PointerCancel { id: touch },
        Default::default(),
    );
    assert!(!tree.pseudo_state(b).contains(PseudoState::ACTIVE));

    let capture = PointerCapture {
        button: PointerButton::Primary,
        id: mouse,
        target: a,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    let moved = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: mouse,
            delta: [5.0, 0.0],
            point: [500.0, 5.0],
        },
        Default::default(),
    );
    assert_eq!(
        (moved.target, moved.pointer_lock, tree.cursor_icon(mouse)),
        (Some(a), Some(true), CursorIcon::Grabbing)
    );
    let cancelled = tree.dispatch(
        root,
        key(KeyCode::Escape, Modifiers::default()),
        Default::default(),
    );
    assert_eq!(
        (cancelled.consumed, cancelled.pointer_lock),
        (true, Some(false))
    );
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::SetPath { source, phase: EditPhase::Cancel, .. }) if source == a)
    );
    assert!(!tree.pseudo_state(a).contains(PseudoState::HOVERED));

    assert!(tree.capture_pointer(capture));
    assert!(
        tree.dispatch(root, InputEvent::WindowFocus(false), Default::default())
            .consumed
    );
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.capture_pointer(capture));
    let _ = tree.remove_subtree(a);
    assert!(tree.pointer_capture(mouse).is_none());
    let response = tree.dispatch(root, up(mouse, 500.0, 5.0), Default::default());
    assert_eq!(response.pointer_lock, Some(false));
    assert!(response.consumed);
}

fn key(key: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    }
}

fn character(key: &str) -> KeyStroke {
    KeyStroke {
        physical_key: None,
        key: KeyCode::Character(key.into()),
        modifiers: Modifiers::PRIMARY,
    }
}

#[test]
fn keyboard_context_menu_bubbles_using_the_focused_nodes_visible_edge() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 50.0)))
        .unwrap();
    let group = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 40.0));
    let target = child(&mut tree, group, Rect::new(18.0, 36.0, 20.0, 26.0));
    tree.set_event_actions(group, &[(EventKind::ContextMenu, ActionId(1))]);
    assert!(tree.set_focus_in(root, target));
    for (code, shift) in [(KeyCode::ContextMenu, false), (KeyCode::Function(10), true)] {
        let response = tree.dispatch(
            root,
            key(
                code,
                Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            ),
            Default::default(),
        );
        assert!(response.consumed);
        assert!(matches!(tree.pending_actions(), [UiAction::Trigger {
            source,
            action: ActionId(1),
            point: Some([18.0, 50.0]),
            ..
        }] if *source == group));
        assert_eq!(tree.drain_actions().count(), 1);
    }
}

#[test]
fn focused_editor_accepts_native_text_after_unhandled_key_down() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, editor).unwrap();
    let plain = || key(KeyCode::Character("7".into()), Modifiers::default());
    let option = || {
        key(
            KeyCode::Character("7".into()),
            Modifiers {
                alt: true,
                ..Default::default()
            },
        )
    };
    let route = |tree: &mut UiTree, event| {
        let response = tree.dispatch(root, event, Default::default());
        (response.consumed, response.accepts_text)
    };

    assert_eq!(route(&mut tree, plain()), (false, false));
    tree.set_text_input(editor, Some(Default::default()));
    tree.set_focus(Some(editor));
    assert_eq!(route(&mut tree, plain()), (true, true));
    assert_eq!(route(&mut tree, option()), (false, true));

    tree.open_layer(
        root,
        Layer::new(editor, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    assert_eq!(route(&mut tree, option()), (true, true));
    assert_eq!(
        route(&mut tree, key(KeyCode::Backspace, Modifiers::default())),
        (true, false)
    );
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "汉".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert_eq!(route(&mut tree, plain()), (true, false));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("汉".into()),
        Default::default(),
    );
    tree.set_event_actions(editor, &[(EventKind::KeyDown, ActionId(1))]);
    assert_eq!(route(&mut tree, plain()), (true, false));
}

#[test]
fn keymap_uses_scope_priority_chords_and_ime_gate() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outer = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(outer, editor).unwrap();
    tree.set_focus(Some(editor));
    tree.set_text_editing(editor, true);
    for (id, context) in [(outer, "panel"), (editor, "editor")] {
        tree.set_key_context(id, Some(ContextTag(context.into())));
    }
    for (context, action) in [
        (None, 1),
        (Some("editor"), 2),
        (Some("panel"), 3),
        (Some("editor"), 4),
    ] {
        tree.keymap_mut().bind(KeyBinding {
            when: None,
            args: None,
            chord: KeyChord::new([character("k").into(), character("s").into()]).unwrap(),
            context: context.map(|s| ContextTag(s.into())),
            action: ActionId(action),
            layer: 0,
            allow_in_text_input: true,
            repeat: false,
            route: Default::default(),
        });
    }
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke {
            physical_key: None,
            key: KeyCode::Character("x".into()),
            modifiers: Modifiers::default(),
        }),
        context: None,
        action: ActionId(5),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
        route: Default::default(),
    });
    fn chord(tree: &mut UiTree, root: NodeId) {
        for ch in ["k", "s"] {
            let response = tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: character(ch),
                    repeat: false,
                },
                Default::default(),
            );
            assert!(response.consumed && !response.accepts_text);
        }
    }
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "你好".into(),
                selection_utf16: Some(fret_core::Utf16Range::new(0, 2))
            },
            Default::default()
        )
        .consumed
    );
    chord(&mut tree, root);
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(
        tree.marked_range_utf16(editor),
        Some(fret_core::Utf16Range::new(4, 6))
    );
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("你好".into()),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        key(KeyCode::Character("x".into()), Modifiers::default()),
        Default::default(),
    );
    assert!(tree.drain_actions().next().is_none());
    chord(&mut tree, root);
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            source,
            action: ActionId(4),
            payload: None,
            source_kind: ChangeSource::Keyboard,
            ..
        }] if *source == editor
    ));
}

#[test]
fn gamepad_modality_and_modal_shield_are_independent_of_pointer_jitter() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    let below = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_focus(Some(below));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(modal)
        .and_then(|mut node| node.set_bounds(Rect::new(50.0, 0.0, 50.0, 30.0)))
        .unwrap();
    let a = child(&mut tree, modal, Rect::new(50.0, 0.0, 20.0, 20.0));
    let b = child(&mut tree, modal, Rect::new(75.0, 0.0, 20.0, 20.0));
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(a));
    tree.set_focus(Some(below));
    assert_eq!(tree.focused(), Some(a));
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            seat: fret_core::SeatId::PRIMARY,
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert_eq!(tree.focused(), Some(b));
    assert!(tree.focus_visible());
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(character("k")),
        context: None,
        action: ActionId(6),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
        route: Default::default(),
    });
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: character("k"),
            repeat: false,
        },
        Default::default(),
    );
    assert!(tree.drain_actions().next().is_none());
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            seat: fret_core::SeatId::PRIMARY,
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        key(KeyCode::Modifier, Modifiers::default()),
        Default::default(),
    );
    for sample in 1..=20 {
        tree.sample_frame_time(sample * 8_000_000);
        let _ = tree.dispatch(
            root,
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                delta: [1.0, 0.0],
                point: [60.0 + sample as f32, 5.0],
            },
            Default::default(),
        );
        assert_eq!(tree.active_input_device(), ActiveInputDevice::Gamepad);
        assert!(!tree.pseudo_state(b).contains(PseudoState::HOVERED));
    }
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [8.0, 0.0],
            point: [88.0, 5.0],
        },
        Default::default(),
    );
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Mouse);
    assert!(tree.pseudo_state(b).contains(PseudoState::HOVERED));
    let dismissed = tree.dispatch(root, down(PointerId::Mouse, 5.0, 5.0), Default::default());
    assert!(dismissed.consumed && dismissed.target.is_none());
    assert_eq!(tree.focused(), Some(b));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    let release = tree.dispatch(root, up(PointerId::Mouse, 5.0, 5.0), Default::default());
    assert!(release.consumed && release.target.is_none());
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert!(tree.resolve_dismiss_attempt(attempt, true));
    assert_eq!(tree.focused(), Some(below));
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn transformed_viewport_hit_uses_fitted_content_and_cues_are_separate() {
    let mut tree = UiTree::new();
    tree.set_cue_capacity(128);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let viewport = tree.spawn(
        NodeKind::viewport(None, fret_render::UvRect::FULL, true),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.append_child(root, viewport).unwrap();
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_viewport_content_size(Some([16.0, 8.0])))
        .unwrap();
    tree.clear_dirty();
    tree.node_mut(viewport)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [100.0, 50.0],
                ..Default::default()
            })
        })
        .unwrap();
    assert!(
        !tree
            .dirty_flags(viewport)
            .intersects(fret_core::DirtyFlags::LAYOUT)
    );
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), None);
    assert_eq!(
        tree.dispatch(
            root,
            down(PointerId::Mouse, 110.0, 60.0),
            Default::default()
        )
        .viewport_hit,
        None
    );
    assert_eq!(
        tree.dispatch(
            root,
            down(PointerId::Mouse, 110.0, 95.0),
            Default::default()
        )
        .viewport_hit,
        Some((viewport, [10.0, 20.0]))
    );
    assert_eq!(tree.focused(), Some(viewport));

    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    for trigger in [
        CueTrigger::Hover,
        CueTrigger::Focus,
        CueTrigger::Click,
        CueTrigger::Disabled,
    ] {
        tree.set_cue(
            button,
            trigger,
            Some(CueSpec {
                cue: CueId("hud.feedback".into()),
                haptic: HapticKind::Light,
                param: None,
            }),
        );
    }
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [1.0, 0.0],
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    let _ = tree.dispatch(root, down(PointerId::Mouse, 5.0, 5.0), Default::default());
    let _ = tree.dispatch(root, up(PointerId::Mouse, 5.0, 5.0), Default::default());
    tree.set_pseudo_state(button, PseudoState::DISABLED, true);
    let _ = tree.dispatch(root, down(PointerId::Mouse, 5.0, 5.0), Default::default());
    assert!(tree.drain_actions().next().is_none());
    let cues = tree.drain_cues().collect::<Vec<_>>();
    assert_eq!(
        cues.iter().map(|cue| cue.trigger).collect::<Vec<_>>(),
        [
            CueTrigger::Hover,
            CueTrigger::Focus,
            CueTrigger::Click,
            CueTrigger::Disabled
        ]
    );
    assert!(
        cues.iter()
            .all(|cue| cue.seat == fret_core::SeatId::PRIMARY)
    );
    assert_eq!(cues[2].screen_pos, [5.0, 5.0]);
}

#[test]
fn layer_changes_clear_old_hover_chains_and_suppress_closed_capture_releases() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    let menu = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    let target = child(&mut tree, menu, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_click_action(target, Some(ActionId(8)));
    let id = PointerId::Mouse;
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id,
            delta: [5.0, 0.0],
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    assert!(tree.pseudo_state(root).contains(PseudoState::HOVERED));
    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
        }),
    )
    .unwrap();
    assert!(!tree.pseudo_state(root).contains(PseudoState::HOVERED));
    let _ = tree.dispatch(root, down(id, 5.0, 5.0), Default::default());
    assert_eq!(
        tree.pointer_capture(id).map(|capture| capture.target),
        Some(target)
    );
    let _ = tree.close_layer(menu);
    let release = tree.dispatch(root, up(id, 5.0, 5.0), Default::default());
    assert!(release.consumed && release.target.is_none());
    assert!(tree.pointer_capture(id).is_none());
    assert!(tree.drain_actions().next().is_none());

    let below = child(&mut tree, root, Rect::new(70.0, 0.0, 20.0, 20.0));
    let _ = tree.dispatch(root, down(id, 75.0, 5.0), Default::default());
    assert_eq!(
        tree.pointer_capture(id).map(|capture| capture.target),
        Some(below)
    );
    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id,
            delta: [0.0; 2],
            point: [75.0, 5.0],
        },
        Default::default(),
    );
    assert!(tree.pointer_capture(id).is_none());
    let _ = tree.close_layer(menu);
    let release = tree.dispatch(root, up(id, 105.0, 5.0), Default::default());
    assert!(release.consumed && release.target.is_none());
}

#[test]
fn viewport_children_capture_click_and_keep_hover_after_matching_release() {
    let mut tree = UiTree::new();
    let viewport = tree.spawn(
        NodeKind::viewport(None, fret_render::UvRect::FULL, true),
        NodeStyle::default(),
    );
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    let button = child(&mut tree, viewport, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.set_click_action(button, Some(ActionId(1)));
    let mouse = PointerId::Mouse;
    let press = tree.dispatch(viewport, down(mouse, 5.0, 5.0), Default::default());
    assert_eq!(
        (press.target, press.viewport_hit, tree.cursor_icon(mouse)),
        (Some(button), None, CursorIcon::Pointer)
    );
    let _ = tree.dispatch(
        viewport,
        InputEvent::PointerUp {
            id: mouse,
            button: PointerButton::Secondary,
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    assert_eq!(tree.pointer_capture(mouse).unwrap().target, button);
    assert!(tree.pseudo_state(button).contains(PseudoState::ACTIVE));
    let _ = tree.dispatch(viewport, up(mouse, 5.0, 5.0), Default::default());
    assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    assert!(!tree.pseudo_state(button).contains(PseudoState::ACTIVE));
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::Trigger {
            action: ActionId(1),
            ..
        })
    ));
}

#[test]
fn modal_shield_cancels_capture_without_routing_to_overlay() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let below = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let overlay = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, overlay, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_event_actions(
        button,
        &[
            (EventKind::PointerMove, ActionId(1)),
            (EventKind::Wheel, ActionId(2)),
        ],
    );
    let id = PointerId::Mouse;
    let motion = InputEvent::PointerMove {
        id,
        delta: [5.0, 0.0],
        point: [5.0, 5.0],
    };
    let _ = tree.dispatch(root, down(id, 5.0, 5.0), Default::default());
    tree.open_layer(
        root,
        Layer::new(overlay, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let wheel = InputEvent::Wheel {
        id,
        delta: [0.0, 8.0],
        modifiers: Modifiers::default(),
        point: [5.0, 5.0],
    };
    for event in [motion.clone(), wheel, motion.clone(), up(id, 5.0, 5.0)] {
        let response = tree.dispatch(root, event, Default::default());
        assert!(response.consumed && response.target.is_none());
        assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    }
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(
        tree.dispatch(root, motion.clone(), Default::default())
            .target,
        Some(button)
    );
    let _ = tree.close_layer(overlay);
    let capture = PointerCapture {
        id,
        button: PointerButton::Primary,
        target: below,
        pointer_lock: false,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    let _ = tree.dispatch(
        root,
        key(KeyCode::Escape, Modifiers::default()),
        Default::default(),
    );
    assert_eq!(
        tree.dispatch(root, motion.clone(), Default::default())
            .target,
        Some(below)
    );
    assert!(tree.capture_pointer(capture));
    assert_eq!(
        tree.dispatch(root, up(id, 5.0, 5.0), Default::default())
            .target,
        Some(below)
    );

    let _ = tree.dispatch(root, down(id, 5.0, 5.0), Default::default());
    let _ = tree.dispatch(
        root,
        key(KeyCode::Escape, Modifiers::default()),
        Default::default(),
    );
    let secondary = tree.dispatch(
        root,
        InputEvent::PointerUp {
            id,
            button: PointerButton::Secondary,
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    assert_eq!(secondary.target, Some(below));
    assert!(
        tree.dispatch(root, motion.clone(), Default::default())
            .target
            .is_none()
    );
    assert!(tree.capture_pointer(capture));
    assert_eq!(
        tree.dispatch(root, motion.clone(), Default::default())
            .target,
        Some(below)
    );
    assert_eq!(
        tree.dispatch(root, up(id, 5.0, 5.0), Default::default())
            .target,
        Some(below)
    );
    assert_eq!(
        tree.dispatch(root, motion, Default::default()).target,
        Some(below)
    );
}

#[test]
fn empty_preedit_and_aborted_chord_allow_edit_keys_inside_modal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let input = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(modal, input).unwrap();
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    tree.set_text_editing(input, true);
    tree.set_event_actions(
        input,
        &[
            (EventKind::KeyDown, ActionId(1)),
            (EventKind::Cancel, ActionId(2)),
        ],
    );
    tree.set_key_context(input, Some(ContextTag("edit".into())));
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::new([character("k").into(), character("s").into()]).unwrap(),
        context: Some(ContextTag("edit".into())),
        action: ActionId(3),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
        route: Default::default(),
    });
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
        }),
    )
    .unwrap();
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: character("k"),
            repeat: false,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        key(KeyCode::Escape, Modifiers::default()),
        Default::default(),
    );
    assert!(tree.layers().contains(popup));
    assert!(tree.drain_actions().next().is_none());
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "汉".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert_eq!(
        tree.marked_range_utf16(input),
        Some(fret_core::Utf16Range::new(0, 1))
    );
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(0, 0)),
        },
        Default::default(),
    );
    assert!(tree.marked_range_utf16(input).is_none());
    let _ = tree.dispatch(
        root,
        key(KeyCode::Backspace, Modifiers::default()),
        Default::default(),
    );
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { source, action: ActionId(1), .. }) if source == input)
    );
}

#[test]
fn ray_epsilon_is_relative_to_basis_and_near_singular_affines_do_not_hit() {
    let ray = Ray3 {
        origin: [0.0; 3],
        dir: [0.0, 0.0, -1.0],
    };
    let quad = WorldUiQuad {
        origin: [0.0, 0.0, -2.0],
        right: [0.0001, 0.0, 0.0],
        down: [0.0, -0.0001, 0.0],
        width_px: 200.0,
        height_px: 100.0,
        pixels_per_unit: 100.0,
    };
    let hit = quad.pick(ray, None).unwrap();
    assert_eq!([hit.x, hit.y], [100.0, 50.0]);
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                scale: [1.0e-4; 2],
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), None);
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.clip_children = true))
        .unwrap();
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                scale: [2_000.0; 2],
                ..Default::default()
            })
        })
        .unwrap();
    assert!((tree.visual_bounds(root).unwrap().width - 40_000.0).abs() < 0.01);
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), Some(root));
}

#[test]
fn releasing_a_capture_rehits_non_touch_hover_without_activating_either_node() {
    for id in [
        PointerId::Mouse,
        PointerId::Pen(2),
        PointerId::Ray(3),
        PointerId::Touch(4),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let first = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
        let second = child(&mut tree, root, Rect::new(20.0, 0.0, 20.0, 20.0));
        tree.set_click_action(first, Some(ActionId(1)));
        tree.set_click_action(second, Some(ActionId(2)));
        let _ = tree.dispatch(root, down(id, 5.0, 5.0), Default::default());
        let _ = tree.dispatch(
            root,
            InputEvent::PointerMove {
                id,
                delta: [20.0, 0.0],
                point: [25.0, 5.0],
            },
            Default::default(),
        );
        assert_eq!(
            tree.pseudo_state(first).contains(PseudoState::HOVERED),
            !matches!(id, PointerId::Touch(_))
        );
        assert_eq!(
            tree.dispatch(root, up(id, 25.0, 5.0), Default::default())
                .target,
            Some(first)
        );
        assert!(!tree.pseudo_state(first).contains(PseudoState::HOVERED));
        assert_eq!(
            tree.pseudo_state(second).contains(PseudoState::HOVERED),
            !matches!(id, PointerId::Touch(_))
        );
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn pointer_leave_clears_only_that_pointer_without_releasing_capture() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let second = child(&mut tree, root, Rect::new(20.0, 0.0, 20.0, 20.0));
    let pen = PointerId::Pen(1);
    let other = PointerId::Pen(2);
    let _ = tree.dispatch(root, down(pen, 10.0, 5.0), Default::default());
    for (id, x) in [(pen, 10.0), (other, 30.0)] {
        let _ = tree.dispatch(
            root,
            InputEvent::PointerMove {
                id,
                delta: [3.0, 0.0],
                point: [x, 5.0],
            },
            Default::default(),
        );
    }
    let hovered = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::HOVERED);
    assert!(hovered(&tree, first));
    assert!(hovered(&tree, second));
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: pen },
        Default::default(),
    );
    assert!(!hovered(&tree, first));
    assert!(hovered(&tree, second));
    assert!(hovered(&tree, root));
    assert_eq!(tree.pointer_capture(pen).unwrap().target, first);
    assert_eq!(
        tree.dispatch(root, up(pen, 30.0, 5.0), Default::default())
            .target,
        Some(first)
    );
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: pen },
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: other },
        Default::default(),
    );
    assert!(!hovered(&tree, second));
    assert!(!hovered(&tree, root));
}

#[test]
fn detaching_an_editor_retires_its_focus_clipboard_ime_and_capture() {
    use fret_core::{behaviors::Interaction, input::PointerCapture};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("ABC".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.set_click_action(editor, Some(ActionId(45)));
    tree.set_focus(Some(editor));
    assert!(tree.set_text_selection_utf16(editor, [0, 3]));
    assert_eq!(tree.copy_selection(root), Some("ABC"));
    let mouse = PointerId::Mouse;
    assert!(tree.capture_pointer(PointerCapture {
        id: mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    tree.detach_subtree(editor).unwrap();
    assert!(tree.focused().is_none());
    assert!(tree.pointer_capture(mouse).is_none());
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.can_interact_in(root, editor, Interaction::Edit));
    // Even explicit focus on a separate layout root must not route input from this root.
    tree.set_focus(Some(editor));
    assert!(
        tree.ime_query(root, &mut fret_core::text::TextLayoutCache::new())
            .is_none()
    );
    assert!(tree.copy_selection(root).is_none());
    for event in [
        InputEvent::TextCommit("lost".into()),
        InputEvent::ImePreedit {
            text: "失".into(),
            selection_utf16: None,
        },
        InputEvent::Confirm {
            seat: fret_core::SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
    ] {
        assert_eq!(tree.dispatch(root, event, Default::default()).target, None);
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("ABC".into())));
}

#[test]
fn moving_a_hovered_editor_out_of_a_modal_clears_old_ancestors_and_recovers_focus() {
    use fret_core::{
        behaviors::{Layer, LayerKind},
        input::PointerPhase,
    };
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let focusable = NodeStyle::default().with(|style| {
        style.focus_mode = fret_core::FocusMode::All;
    });
    let editor = tree.spawn(NodeKind::Text("old".into()), focusable.clone());
    let fallback = tree.spawn(NodeKind::Box, focusable);
    tree.append_child(modal, fallback).unwrap();
    tree.append_child(modal, branch).unwrap();
    tree.append_child(branch, editor).unwrap();
    for id in [modal, branch, editor] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
            .unwrap();
    }
    tree.set_text_input(editor, Some(Default::default()));
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([12.0, 0.0]).at(PointerId::Mouse, [8.0, 8.0]),
        Default::default(),
    );
    assert!(tree.pseudo_state(branch).contains(PseudoState::HOVERED));
    tree.append_child(root, editor).unwrap();
    assert!(!tree.pseudo_state(branch).contains(PseudoState::HOVERED));
    assert_eq!(tree.focused(), Some(fallback));
    assert!(!tree.is_text_editing(editor));
}

#[test]
fn rotated_child_clip_uses_the_containers_local_rectangle() {
    use fret_core::Transform2d;
    let mut tree = UiTree::new();
    let clip = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
        }),
    );
    let child = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(clip, child).unwrap();
    tree.node_mut(clip)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_bounds(Rect::new(-20.0, -20.0, 60.0, 60.0)))
        .unwrap();
    tree.node_mut(clip)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                rotation: std::f32::consts::FRAC_PI_4,
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(tree.hit_test(clip, [10.0, 10.0]), Some(child));
    assert!(tree.visual_bounds(clip).unwrap().contains(-3.0, -3.0));
    assert_eq!(tree.hit_test(clip, [-3.0, -3.0]), None);
}

#[test]
fn menu_over_modal_receives_keys_and_blurs_its_editor_on_background_click() {
    use fret_core::input::PointerPhase;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    let focusable = NodeStyle::default().with(|style| {
        style.focus_mode = fret_core::FocusMode::All;
    });
    let button = tree.spawn(NodeKind::Box, focusable.clone());
    let editor = tree.spawn(NodeKind::Text("draft".into()), focusable);
    tree.append_child(menu, editor).unwrap();
    tree.append_child(menu, button).unwrap();
    tree.node_mut(menu)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    tree.node_mut(editor)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 50.0, 20.0)))
        .unwrap();
    tree.node_mut(button)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 40.0, 50.0, 20.0)))
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.set_click_action(button, Some(ActionId(78)));
    for (layer, kind, block_shortcuts) in [
        (modal, LayerKind::Modal, true),
        (menu, LayerKind::Menu, false),
    ] {
        tree.open_layer(
            root,
            Layer::new(layer, kind).with(|layer| {
                layer.block_shortcuts = block_shortcuts;
            }),
        )
        .unwrap();
    }
    tree.set_focus(Some(editor));
    assert!(tree.is_text_editing(editor));
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [80.0, 80.0]),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [80.0, 80.0]),
        Default::default(),
    );
    assert!(!tree.is_text_editing(editor));
    tree.set_focus(Some(button));
    assert!(
        tree.dispatch(
            root,
            InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad
            },
            Default::default()
        )
        .consumed
    );
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { action: ActionId(78), source, .. }) if source == button)
    );
}

#[test]
fn hiding_disabling_or_covering_a_branch_releases_pointer_lock_immediately() {
    use fret_core::{input::PointerPhase, layout::Display};
    for change in 0..3 {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let button = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.append_child(root, button).unwrap();
        for id in [root, button] {
            tree.node_mut(id)
                .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
                .unwrap();
        }
        let mouse = PointerId::Mouse;
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([8.0, 0.0]).at(mouse, [8.0, 8.0]),
            Default::default(),
        );
        assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
        assert!(tree.capture_pointer(PointerCapture {
            id: mouse,
            target: button,
            button: PointerButton::Primary,
            pointer_lock: true,
            cancel_on_escape: true
        }));
        assert_eq!(tree.take_pointer_lock_request(), Some(true));
        match change {
            0 => tree
                .node_mut(root)
                .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
                .unwrap(),
            1 => tree.set_pseudo_state(root, PseudoState::DISABLED, true),
            _ => {
                let layer = tree.spawn(NodeKind::Box, NodeStyle::default());
                tree.open_layer(
                    root,
                    Layer::new(layer, LayerKind::Modal).with(|layer| {
                        layer.block_shortcuts = true;
                    }),
                )
                .unwrap();
            }
        }
        assert_eq!(tree.take_pointer_lock_request(), Some(false));
        assert!(tree.pointer_capture(mouse).is_none());
        assert!(!tree.pseudo_state(button).contains(PseudoState::HOVERED));
    }
}

#[test]
fn closed_layer_does_not_restore_its_return_editor_after_it_leaves_the_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("opener".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    assert!(tree.set_focus_in(root, editor));
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let stash = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(stash, editor).unwrap();
    assert!(tree.close_layer(popup));
    assert_eq!(tree.focused(), None);
    assert!(!tree.is_text_editing(editor));
}

#[test]
fn reparenting_to_a_detached_container_retires_capture_editing_and_focus() {
    use fret_core::input::PointerPhase;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("original".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, editor).unwrap();
    for id in [root, branch, editor] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 30.0, 30.0)))
            .unwrap();
    }
    tree.set_text_input(editor, Some(Default::default()));
    let mouse = PointerId::Mouse;
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([9.0, 0.0]).at(mouse, [10.0, 10.0]),
        Default::default(),
    );
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.capture_pointer(PointerCapture {
        id: mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "仮".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    assert!(tree.marked_range_utf16(editor).is_some());
    let stash = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(stash, branch).unwrap();
    assert_eq!(tree.focused(), None);
    assert_eq!(tree.pointer_capture(mouse), None);
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.is_text_editing(editor));
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("original".into())));
    assert!(!tree.set_focus_in(root, editor));
}

#[test]
fn attaching_a_standalone_session_or_moving_it_under_a_disabled_sibling_retires_it() {
    use fret_core::semantics::{SemanticsFlags as F, SemanticsNode};

    for already_attached in [false, true] {
        let mut tree = UiTree::new();
        let owner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let blocked = child(&mut tree, owner, Rect::new(25.0, 0.0, 20.0, 20.0));
        tree.node_mut(blocked)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|sem| sem.flags = F::DISABLED),
                ))
            })
            .unwrap();
        let branch = tree.spawn(
            NodeKind::Text("original".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        );
        tree.node_mut(branch)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
            .unwrap();
        if already_attached {
            tree.append_child(owner, branch).unwrap();
        }
        let surface = if already_attached { owner } else { branch };
        let overlay = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.open_layer(
            surface,
            Layer::new(overlay, LayerKind::Popover).with(|layer| layer.anchor = Some(branch)),
        )
        .unwrap();
        tree.set_text_input(branch, Some(Default::default()));
        assert!(tree.set_focus_in(surface, branch));
        assert!(tree.capture_pointer(PointerCapture {
            id: PointerId::Mouse,
            target: branch,
            button: PointerButton::Primary,
            pointer_lock: true,
            cancel_on_escape: true,
        }));
        let _ = tree.dispatch(
            surface,
            InputEvent::ImePreedit {
                text: "仮".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        assert!(tree.marked_range_utf16(branch).is_some());

        let destination = if already_attached { blocked } else { owner };
        tree.append_child(destination, branch).unwrap();
        assert_eq!(tree.focused(), None);
        assert_eq!(tree.pointer_capture(PointerId::Mouse), None);
        assert!(!tree.is_text_editing(branch));
        assert!(!tree.layers().contains(overlay));
        assert_eq!(tree.kind(branch), Some(&NodeKind::Text("original".into())));
    }
}

#[test]
fn foreign_surface_pointer_events_cannot_cancel_or_replace_a_capture() {
    use fret_core::input::PointerPhase;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    let foreign = child(&mut tree, other, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.set_click_action(button, Some(ActionId(1)));
    tree.set_click_action(foreign, Some(ActionId(2)));

    let id = PointerId::Mouse;
    assert_eq!(
        tree.dispatch(root, down(id, 5.0, 5.0), Default::default())
            .target,
        Some(button)
    );
    for event in [
        PointerPhase::Move([6.0, 0.0]).at(id, [5.0, 5.0]),
        InputEvent::PointerCancel { id },
        InputEvent::WindowFocus(false),
        down(id, 5.0, 5.0),
        up(id, 5.0, 5.0),
    ] {
        assert!(!tree.dispatch(other, event, Default::default()).consumed);
        assert_eq!(tree.pointer_capture(id).unwrap().target, button);
    }
    assert!(
        tree.dispatch(root, up(id, 5.0, 5.0), Default::default())
            .consumed
    );
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(1),
            ..
        }]
    ));
}

#[test]
fn a_modified_dead_key_matches_its_unmodified_letter_regardless_of_case() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mods = Modifiers {
        alt: true,
        shift: true,
        ..Default::default()
    };
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke::logical(KeyCode::Character("é".into()), mods)),
        action: ActionId(43),
        context: None,
        allow_in_text_input: false,
        layer: 0,
        repeat: false,
        route: Default::default(),
    });
    let response = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Dead(Some('É')), mods),
            repeat: false,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(43),
            ..
        }]
    ));
}

#[test]
fn detached_layer_cannot_bypass_an_unavailable_surface_or_paint_its_caret() {
    use fret_core::{
        paint::{PaintCache, extract_draw_list},
        semantics::{SemanticsFlags as F, SemanticsNode},
        text::TextLayoutCache,
    };
    use fret_render::{DrawCmd, DrawList};
    for flag in [F::HIDDEN, F::DISABLED] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editor = tree.spawn(
            NodeKind::Text("draft".into()),
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        tree.append_child(popup, editor).unwrap();
        tree.node_mut(editor)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 24.0)))
            .unwrap();
        tree.set_text_input(editor, Some(Default::default()));
        tree.set_text_editing(editor, true);
        assert!(tree.is_text_editing(editor));
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(SemanticsNode::default().with(|node| {
                    node.flags = flag;
                })))
            })
            .unwrap();
        tree.open_layer(
            root,
            Layer::new(popup, LayerKind::Modal).with(|layer| {
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();
        let mut cache = TextLayoutCache::new();
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            root,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert!(
            !draw
                .commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. }))
        );
        let _ = tree.cancel_text_editing(editor);
        tree.set_focus(Some(editor));
        tree.set_text_editing(editor, true);
        assert_eq!(tree.focused(), None);
        assert!(!tree.is_text_editing(editor));
        assert!(!tree.capture_pointer(PointerCapture {
            id: PointerId::Mouse,
            target: editor,
            button: PointerButton::Primary,
            pointer_lock: false,
            cancel_on_escape: false,
        }));
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        assert!(tree.set_focus_in(root, editor));
        extract_draw_list(
            &tree,
            root,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert!(
            draw.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. }))
        );
    }
}

#[test]
fn active_popover_editor_wants_keys_above_an_unavailable_modal_and_keeps_its_trap() {
    use fret_core::behaviors::FocusScope;
    use fret_core::semantics::{SemanticsFlags as F, SemanticsNode};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let behind = child(&mut tree, modal, Rect::new(50.0, 50.0, 20.0, 20.0));
    tree.node_mut(modal)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = F::DISABLED;
            })))
        })
        .unwrap();
    let popover = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trap = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(popover, trap).unwrap();
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(trap, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    let other = child(&mut tree, trap, Rect::new(0.0, 20.0, 20.0, 20.0));
    let outside = child(&mut tree, popover, Rect::new(20.0, 0.0, 20.0, 20.0));
    tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    tree.open_layer(
        root,
        Layer::new(popover, LayerKind::Popover).with(|layer| layer.anchor = Some(behind)),
    )
    .unwrap();
    assert!(!tree.wants_keyboard(root));
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.is_text_editing(editor) && tree.wants_keyboard(root));
    tree.node_mut(modal)
        .and_then(|mut node| node.set_semantics(None))
        .unwrap();
    assert!(!tree.set_focus_in(root, behind));
    assert!(!tree.set_focus_in(root, outside));
    for expected in [other, editor] {
        let _ = tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke {
                    physical_key: None,
                    key: KeyCode::Tab,
                    modifiers: Modifiers::default(),
                },
                repeat: false,
            },
            Default::default(),
        );
        assert_eq!(tree.focused(), Some(expected));
    }
}

#[test]
fn passive_hud_wheel_and_non_primary_buttons_pass_through_without_blurring() {
    use fret_core::input::PointerPhase;
    use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let text = tree.spawn(
        NodeKind::Text("HUD".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(90.0);
            style.height = Length::Px(20.0);
        }),
    );
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle::default().with(|style| {
            style.height = Length::Px(20.0);
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    let scroll = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(90.0);
            style.height = Length::Px(20.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let rows = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(40.0);
            style.flex_shrink = 0.0;
        }),
    );
    for id in [text, editor, scroll] {
        tree.append_child(root, id).unwrap();
    }
    tree.append_child(scroll, rows).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.set_focus(Some(editor));
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 90.0])));
    let mouse = PointerId::Mouse;
    let wheel = |y| PointerPhase::Wheel([0.0, 20.0], Default::default()).at(mouse, [5.0, y]);
    let passive = tree.dispatch(root, wheel(5.0), Default::default());
    assert_eq!(passive.target, Some(text));
    assert!(!passive.consumed);
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            assert!(
                !tree
                    .dispatch(root, phase.at(mouse, [5.0, 5.0]), Default::default())
                    .consumed
            );
            assert_eq!(tree.focused(), Some(editor));
        }
    }
    assert!(
        tree.dispatch(root, wheel(45.0), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(scroll), [0.0, 20.0]);
    assert!(
        !tree
            .dispatch(root, wheel(45.0), Default::default())
            .consumed
    );
    tree.set_event_actions(
        text,
        &[
            (EventKind::Wheel, ActionId(1)),
            (EventKind::ContextMenu, ActionId(2)),
        ],
    );
    assert!(tree.dispatch(root, wheel(5.0), Default::default()).consumed);
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Secondary).at(mouse, [5.0, 5.0]),
            Default::default()
        )
        .consumed
    );
    assert!(matches!(
        tree.pending_actions(),
        [
            UiAction::Trigger {
                action: ActionId(1),
                ..
            },
            UiAction::Trigger {
                action: ActionId(2),
                ..
            }
        ]
    ));
    assert_eq!(tree.focused(), Some(editor));
    tree.set_text_editing(editor, false);
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert_eq!(tree.focused(), None);
}

#[test]
fn pointer_leave_clears_pressed_pseudo_until_the_pointer_moves_back_inside() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 20.0));
    tree.set_click_action(button, Some(ActionId(35)));
    let mouse = PointerId::Mouse;
    let dispatch = |tree: &mut UiTree, event| tree.dispatch(root, event, Default::default());
    let active = |tree: &UiTree| tree.pseudo_state(button).contains(PseudoState::ACTIVE);
    dispatch(&mut tree, down(mouse, 5.0, 5.0));
    assert!(active(&tree));
    dispatch(&mut tree, InputEvent::PointerLeave { id: mouse });
    assert!(!active(&tree));
    assert_eq!(tree.pointer_capture(mouse).unwrap().target, button);
    dispatch(&mut tree, PointerPhase::Move([0.0; 2]).at(mouse, [5.0; 2]));
    assert!(active(&tree));
    dispatch(&mut tree, InputEvent::PointerLeave { id: mouse });
    dispatch(
        &mut tree,
        PointerPhase::Up(PointerButton::Primary).at(mouse, [f32::NAN; 2]),
    );
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn composite_press_can_release_on_a_sibling_with_the_same_activation_owner() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 20.0));
    let icon = tree.spawn(NodeKind::Box, NodeStyle::default());
    let label = tree.spawn(NodeKind::Text("label".into()), NodeStyle::default());
    tree.append_child(button, icon).unwrap();
    tree.append_child(button, label).unwrap();
    tree.node_mut(icon)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| node.set_bounds(Rect::new(25.0, 0.0, 30.0, 20.0)))
        .unwrap();
    tree.set_click_action(button, Some(ActionId(35)));
    let active = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::ACTIVE);
    let mouse = PointerId::Mouse;
    let _ = tree.dispatch(root, down(mouse, 9.0, 5.0), Default::default());
    assert!(active(&tree, icon) && active(&tree, button));
    assert!(!active(&tree, root) && !active(&tree, label));
    for (point, expected) in [([70.0, 5.0], false), ([35.0, 5.0], true)] {
        let _ = tree.dispatch(
            root,
            InputEvent::PointerMove {
                id: mouse,
                point,
                delta: [0.0; 2],
            },
            Default::default(),
        );
        assert_eq!(active(&tree, icon), expected);
        assert_eq!(active(&tree, button), expected);
        assert_eq!(tree.pointer_capture(mouse).unwrap().target, icon);
    }
    let released = tree.dispatch(root, up(mouse, 35.0, 5.0), Default::default());
    assert!(released.consumed);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(35), .. }] if *source == button)
    );
    assert!(!active(&tree, icon) && !active(&tree, button));
}

#[test]
fn arrows_in_interactive_viewports_preserve_focus_until_explicit_navigation() {
    use fret_render::UvRect;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let viewport = tree.spawn(
        NodeKind::viewport(Some(TextureId(8)), UvRect::FULL, true),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, viewport).unwrap();
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    let button = child(&mut tree, root, Rect::new(40.0, 0.0, 20.0, 20.0));
    let key = |key| InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
            modifiers: Modifiers::default(),
        },
        repeat: false,
    };
    let _ = tree.dispatch(root, down(PointerId::Mouse, 5.0, 5.0), Default::default());
    assert!(tree.wants_keyboard(root));
    let arrow = tree.dispatch(
        root,
        key(KeyCode::Arrow(NavDirection::Right)),
        Default::default(),
    );
    assert!(!arrow.consumed);
    assert_eq!(arrow.target, Some(viewport));
    assert_eq!(tree.input_navigation(), None);
    assert!(
        tree.dispatch(root, key(KeyCode::Tab), Default::default())
            .consumed
    );
    assert_eq!(tree.focused(), Some(button));
    assert!(tree.set_focus_in(root, viewport));
    assert!(
        tree.dispatch(root, key(KeyCode::Escape), Default::default())
            .consumed
    );
    assert_eq!(tree.focused(), None);
}

#[test]
fn unavailable_surface_does_not_switch_device_or_consume_another_surfaces_chord() {
    use fret_core::SeatId;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let unavailable = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_pseudo_state(unavailable, PseudoState::DISABLED, true);
    let stroke =
        |letter: &str| KeyStroke::logical(KeyCode::Character(letter.into()), Modifiers::PRIMARY);
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::new([stroke("k").into(), stroke("s").into()]).unwrap(),
        context: None,
        action: ActionId(15),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
        route: Default::default(),
    });
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: stroke("k"),
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Keyboard);
    let cancel = tree.dispatch(
        unavailable,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
        Default::default(),
    );
    assert!(!cancel.consumed);
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Keyboard);
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: stroke("s"),
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(15),
            ..
        }]
    ));
}

#[test]
fn scale_ratio_uses_begin_value_and_merges_only_the_active_channel() {
    use fret_core::{EditMode, UiValue, value::VectorChannel};

    let baseline = UiValue::F64(12.0);
    for (ratio, expected) in [(1.0, 12.0), (2.0, 24.0), (0.5, 6.0), (-0.25, -3.0)] {
        assert_eq!(
            EditMode::ScaleRatio(ratio).apply_to(&baseline),
            Some(UiValue::F64(expected))
        );
    }
    let baseline = UiValue::Vec3([4.0, 8.0, 16.0]);
    let latest = UiValue::Vec3([42.0, 72.0, 176.0]);
    for (ratio, y) in [(2.0, 16.0), (0.5, 4.0), (1.0, 8.0)] {
        assert_eq!(
            EditMode::ScaleRatio(ratio).apply_channel(VectorChannel::Y, &baseline, &latest),
            Some(UiValue::Vec3([42.0, y, 176.0]))
        );
    }
    for ratio in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mode = EditMode::ScaleRatio(ratio);
        assert_eq!(mode.apply_to(&UiValue::I64(10)), None);
        assert_eq!(
            mode.apply_channel(VectorChannel::Y, &baseline, &latest),
            None
        );
    }
    assert_eq!(
        EditMode::ScaleRatio(2.0).apply_to(&UiValue::F64(f64::MAX)),
        None
    );
    assert_eq!(
        EditMode::ScaleRatio(1.0).apply_to(&UiValue::I64(i64::MAX - 1)),
        Some(UiValue::I64(i64::MAX - 1))
    );
    assert_eq!(
        EditMode::ScaleRatio(0.5).apply_to(&UiValue::I64(7)),
        Some(UiValue::I64(4))
    );
    assert_eq!(
        EditMode::ScaleRatio(2.0).apply_to(&UiValue::U64(7)),
        Some(UiValue::U64(14))
    );
    assert_eq!(
        EditMode::RelativeDelta(0.5).apply_to(&UiValue::I64(7)),
        Some(UiValue::I64(8))
    );
    assert_eq!(
        EditMode::Absolute(UiValue::Bool(true)).apply_to(&UiValue::I64(7)),
        Some(UiValue::Bool(true))
    );
}
