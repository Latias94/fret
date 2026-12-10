use fret_core::EventKind;
use fret_core::input::{CaptureIntercept as C, CaptureRule, PointerPhase};
use fret_core::layout::{
    Direction, EdgeInsets, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, DirtyFlags, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerFilter, PointerId, PseudoState, Transform2d, UiAction, UiTree,
};
use fret_render::{Color, Corners, DrawList, Rect};

fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(parent, id).unwrap();
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    id
}

fn actions(tree: &mut UiTree) -> Vec<(NodeId, ActionId)> {
    tree.drain_actions()
        .map(|action| match action {
            UiAction::Trigger { source, action, .. } => (source, action),
            other => panic!("unexpected action {other:?}"),
        })
        .collect()
}

#[test]
fn controller_registration_closes_at_the_first_pointer_sample() {
    use fret_core::{
        CandidateState, GestureAdmissionError, GestureSpec, OwnerStamp, SequencePhase,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 40.0));
    let owner = OwnerStamp {
        node: target,
        occupant: tree.occupant_epoch(target).unwrap(),
        registration_gen: 1,
    };
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let origin = [10.0, 10.0];
    let moved = [24.0, 10.0];
    let spec = GestureSpec::FreeDrag { slop: 6.0 };
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(button).at(pointer, origin),
        Default::default(),
    );
    let gesture = tree.pointer_gesture(root, pointer, button).unwrap();
    assert_eq!(
        tree.gesture_arena().sequence(gesture).unwrap().phase,
        SequencePhase::Pending
    );
    let candidate = tree
        .register_control_gesture_candidate(gesture, owner, spec, false)
        .unwrap();

    let _ = tree.dispatch(
        root,
        PointerPhase::Move([0.0; 2]).at(pointer, origin),
        Default::default(),
    );
    assert_eq!(
        tree.gesture_arena().candidate_state(gesture, candidate),
        Some(CandidateState::Pending)
    );
    assert_eq!(
        tree.register_control_gesture_candidate(gesture, owner, spec, true),
        Err(GestureAdmissionError::Sealed)
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([14.0, 0.0]).at(pointer, moved),
        Default::default(),
    );
    assert_eq!(
        tree.gesture_arena().sequence(gesture).unwrap().winner,
        Some(candidate)
    );
    assert_eq!(
        tree.register_control_gesture_candidate(gesture, owner, spec, true),
        Err(GestureAdmissionError::Sealed)
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(button).at(pointer, moved),
        Default::default(),
    );
    assert_eq!(
        tree.gesture_arena().sequence(gesture).unwrap().phase,
        SequencePhase::Ended
    );
}

#[test]
fn collection_precedes_sealing_and_stationary_hold_claims_on_its_deadline() {
    use fret_core::{
        CandidateState, GestureCollector, GestureDelivery, GestureRegistration, GestureSpec,
        OwnerStamp, PointerDispatchOptions, SequencePhase,
    };
    use std::cell::Cell;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 80.0, 40.0));
    tree.set_click_action(target, Some(ActionId(1)));
    let press = Cell::new(None);
    let mut collect = |collector: &mut GestureCollector<'_>| {
        let id = collector.gesture();
        assert_eq!(collector.target(), target);
        assert_eq!(
            collector.tree().gesture_arena().sequence(id).unwrap().phase,
            SequencePhase::Collecting
        );
        let candidate = collector
            .register(GestureRegistration {
                owner: OwnerStamp {
                    node: target,
                    occupant: collector.tree().occupant_epoch(target).unwrap(),
                    registration_gen: 1,
                },
                spec: GestureSpec::Hold {
                    min_duration_ms: 300,
                },
                depth: 1,
                immediate: false,
                strict_tap: false,
            })
            .unwrap();
        press.set(Some((id, candidate)));
    };
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    assert!(
        tree.dispatch_with_pointer_options(
            root,
            PointerPhase::Down(button).at(pointer, [12.0; 2]),
            Default::default(),
            PointerDispatchOptions {
                collect_gestures: Some(&mut collect),
                ..Default::default()
            },
        )
        .consumed
    );
    let (id, candidate) = press.get().unwrap();
    let deadline = tree.next_gesture_deadline().unwrap();
    assert_eq!(deadline, 300_000_000);
    assert!(tree.advance_gestures(deadline - 1).is_empty());
    assert!(tree.advance_gestures(0).is_empty());
    assert_eq!(
        tree.gesture_arena().candidate_state(id, candidate),
        Some(CandidateState::Pending)
    );
    let events = tree.advance_gestures(deadline);
    assert!(events.iter().any(|event| event.candidate == candidate
        && event.delivery == GestureDelivery::Begin { delta: [0.0; 2] }));
    assert_eq!(tree.next_gesture_deadline(), None);
    assert!(!tree.pseudo_state(target).contains(PseudoState::ACTIVE));
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(button).at(pointer, [12.0; 2]),
        Default::default(),
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn losing_a_strict_tap_does_not_clear_the_shared_press_for_a_loose_tap() {
    use fret_core::{
        CandidateState, GestureCollector, GestureRegistration, GestureSpec, OwnerStamp,
        PointerDispatchOptions,
    };
    use std::cell::Cell;

    for strict_builtin in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let target = child(&mut tree, root, Rect::new(0.0, 0.0, 80.0, 40.0));
        tree.set_click_action(target, Some(ActionId(1)));
        tree.set_strict_pointer_tap(target, strict_builtin);
        let press = Cell::new(None);
        let mut collect = |collector: &mut GestureCollector<'_>| {
            let candidate = collector
                .register(GestureRegistration {
                    owner: OwnerStamp {
                        node: target,
                        occupant: collector.tree().occupant_epoch(target).unwrap(),
                        registration_gen: 1,
                    },
                    spec: GestureSpec::Tap,
                    depth: 2,
                    immediate: false,
                    strict_tap: !strict_builtin,
                })
                .unwrap();
            press.set(Some((collector.gesture(), candidate)));
        };
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        let _ = tree.dispatch_with_pointer_options(
            root,
            PointerPhase::Down(button).at(pointer, [10.0; 2]),
            Default::default(),
            PointerDispatchOptions {
                collect_gestures: Some(&mut collect),
                ..Default::default()
            },
        );
        let (gesture, candidate) = press.get().unwrap();
        let moved = [30.0, 10.0];
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([20.0, 0.0]).at(pointer, moved),
            Default::default(),
        );
        assert_eq!(
            tree.gesture_arena().candidate_state(gesture, candidate),
            Some(if strict_builtin {
                CandidateState::Pending
            } else {
                CandidateState::Rejected
            })
        );
        assert!(tree.pseudo_state(target).contains(PseudoState::ACTIVE));
        let _ = tree.dispatch(
            root,
            PointerPhase::Up(button).at(pointer, moved),
            Default::default(),
        );
        assert_eq!(actions(&mut tree), [(target, ActionId(1))]);
    }
}

#[test]
fn winning_gesture_samples_project_absolute_and_locked_relative_movement() {
    use fret_core::input::PointerLockCursor;
    use fret_core::{
        DragAxis, GestureCollector, GestureRegistration, GestureSpec, OwnerStamp,
        PointerDispatchOptions,
    };
    use std::cell::Cell;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 100.0));
    tree.node_mut(target)
        .unwrap()
        .set_transform(Transform2d {
            scale: [0.5, 2.0],
            ..Default::default()
        })
        .unwrap();
    tree.set_control_activation(target, true);
    let press = Cell::new(None);
    let mut collect = |collector: &mut GestureCollector<'_>| {
        let candidate = collector
            .register(GestureRegistration {
                owner: OwnerStamp {
                    node: target,
                    occupant: collector.tree().occupant_epoch(target).unwrap(),
                    registration_gen: 1,
                },
                spec: GestureSpec::AxisDrag {
                    axis: DragAxis::Horizontal,
                    slop: 2.0,
                },
                depth: 1,
                immediate: false,
                strict_tap: false,
            })
            .unwrap();
        press.set(Some((collector.gesture(), candidate)));
    };
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let down = tree.visual_bounds(target).unwrap();
    let start = [down.x + 10.0, down.y + 30.0];
    let moved = [start[0] + 4.0, start[1] + 6.0];
    let _ = tree.dispatch_with_pointer_options(
        root,
        PointerPhase::Down(button).at(pointer, start),
        Default::default(),
        PointerDispatchOptions {
            collect_gestures: Some(&mut collect),
            ..Default::default()
        },
    );
    let (gesture, candidate) = press.get().unwrap();
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([90.0, 80.0]).at(pointer, moved),
        Default::default(),
    );
    let begin = tree.gesture_arena().last_sample(gesture).unwrap();
    assert_eq!(begin.candidate, candidate);
    assert_eq!(begin.local_delta(), Some([8.0, 3.0]));
    assert!(tree.capture_gesture_edit_pointer(
        gesture,
        candidate,
        fret_core::input::PointerCapture {
            id: pointer,
            button,
            target,
            pointer_lock: true,
            cancel_on_escape: true
        },
        PointerLockCursor::Hidden,
    ));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([3.0, -2.0]).at(pointer, moved),
        Default::default(),
    );
    assert_eq!(
        tree.gesture_arena()
            .last_sample(gesture)
            .unwrap()
            .local_delta(),
        Some([6.0, -1.0])
    );
}

#[test]
fn window_blur_releases_pointer_lock_and_capture_and_clears_modifiers() {
    use fret_core::input::PointerCapture;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let owner = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 40.0));
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    tree.set_click_action(owner, Some(ActionId(22)));
    tree.set_input_modifiers(Modifiers {
        ctrl: true,
        shift: true,
        ..Default::default()
    });
    assert!(tree.capture_pointer(PointerCapture {
        id: pointer,
        button,
        target: owner,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    let response = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert_eq!(response.pointer_lock, Some(false));
    assert!(tree.pointer_capture(pointer).is_none());
    assert_eq!(tree.input_modifiers(), Modifiers::default());
    assert!(!tree.window_has_focus(root));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(button).at(pointer, [10.0, 10.0]),
        Default::default(),
    );
    assert!(tree.pending_actions().is_empty());
    for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
        let _ = tree.dispatch(root, phase.at(pointer, [10.0, 10.0]), Default::default());
    }
    assert_eq!(actions(&mut tree), [(owner, ActionId(22))]);
}

#[test]
fn capture_runs_outer_first_then_intercepts_pointer_key_and_wheel_before_the_target() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let pane = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 40.0));
    let button = child(&mut tree, pane, Rect::new(0.0, 0.0, 25.0, 25.0));
    let sibling = child(&mut tree, root, Rect::new(70.0, 0.0, 20.0, 20.0));
    for target in [button, sibling] {
        tree.node_mut(target)
            .unwrap()
            .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
            .unwrap();
    }
    tree.set_event_actions(
        button,
        &[
            (EventKind::PointerDown, ActionId(3)),
            (EventKind::KeyDown, ActionId(4)),
            (EventKind::Wheel, ActionId(5)),
        ],
    );
    tree.set_click_action(button, Some(ActionId(6)));
    tree.set_capture_rules(
        root,
        &[CaptureRule {
            events: C::all(),
            action: Some(ActionId(1)),
            stop: false,
        }],
    );
    tree.set_capture_rules(
        pane,
        &[CaptureRule {
            events: C::all(),
            action: Some(ActionId(2)),
            stop: true,
        }],
    );
    let mouse = PointerId::Mouse;
    let primary = PointerButton::Primary;
    tree.set_focus(Some(sibling));
    let press = tree.dispatch(
        root,
        PointerPhase::Down(primary).at(mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert!(press.consumed && press.target == Some(pane));
    assert_eq!(tree.focused(), Some(sibling));
    assert!(tree.pointer_capture(mouse).is_none());
    assert_eq!(
        actions(&mut tree),
        [(root, ActionId(1)), (pane, ActionId(2))]
    );
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Up(primary).at(mouse, [5.0, 5.0]),
            Default::default()
        )
        .consumed
    );
    assert!(actions(&mut tree).is_empty());
    tree.set_focus(Some(button));
    let key = InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Character("x".into()),
            modifiers: Modifiers::default(),
        },
        repeat: false,
    };
    for event in [
        key,
        PointerPhase::Wheel([0.0, 20.0], Default::default()).at(mouse, [5.0, 5.0]),
    ] {
        let response = tree.dispatch(root, event, Default::default());
        assert!(response.consumed && response.target == Some(pane));
        assert_eq!(
            actions(&mut tree),
            [(root, ActionId(1)), (pane, ActionId(2))]
        );
    }
    tree.set_capture_rules(pane, &[]);
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(primary).at(mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert_eq!(
        actions(&mut tree),
        [(root, ActionId(1)), (button, ActionId(3))]
    );
}

#[test]
fn touch_slop_distinguishes_clicking_a_child_from_scrolling_its_parent() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.height = Length::Px(25.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let button = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(75.0);
            style.flex_shrink = 0.0;
        }),
    );
    tree.append_child(root, button).unwrap();
    tree.set_click_action(button, Some(ActionId(7)));
    tree.layout(LayoutPass::new(ViewportMetrics::new([50.0, 25.0])));
    let primary = PointerButton::Primary;
    for (finger, travel) in [(1, 5.0), (2, 10.0)] {
        let touch = PointerId::Touch(finger);
        assert_eq!(
            tree.dispatch(
                root,
                PointerPhase::Down(primary).at(touch, [5.0, 20.0]),
                Default::default()
            )
            .target,
            Some(button)
        );
        let point = [5.0, 20.0 - travel];
        let moved = tree.dispatch(
            root,
            PointerPhase::Move([0.0, -travel]).at(touch, point),
            Default::default(),
        );
        if travel > 8.0 {
            assert_eq!(moved.target, Some(root));
            assert_eq!(tree.scroll_offset(root), [0.0, travel]);
            assert!(!tree.pseudo_state(button).contains(PseudoState::ACTIVE));
            let _ = tree.dispatch(
                root,
                PointerPhase::Move([0.0, -3.0]).at(touch, [5.0, point[1] - 3.0]),
                Default::default(),
            );
            assert_eq!(tree.scroll_offset(root), [0.0, 13.0]);
        } else {
            assert_eq!(moved.target, Some(button));
            assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        }
        assert!(
            tree.dispatch(
                root,
                PointerPhase::Up(primary).at(touch, point),
                Default::default()
            )
            .consumed
        );
        assert_eq!(
            actions(&mut tree),
            if travel > 8.0 {
                vec![]
            } else {
                vec![(button, ActionId(7))]
            }
        );
    }
}

#[test]
fn active_touch_scroll_hands_its_remainder_to_the_parent() {
    for contain in [false, true] {
        let mut tree = UiTree::new();
        tree.set_reduced_motion(true);
        let scroller = |height| {
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(height);
                style.flex_direction = FlexDirection::Column;
                style.flex_shrink = 0.0;
                style.overflow_y = Overflow::Scroll;
            })
        };
        let root = tree.spawn(NodeKind::Box, scroller(80.0));
        let inner = tree
            .spawn_child(
                root,
                NodeKind::Box,
                scroller(60.0).with(|style| {
                    if contain {
                        style.overscroll_behavior = fret_core::layout::OverscrollBehavior::Contain;
                    }
                }),
            )
            .unwrap();
        for (parent, height) in [(inner, 80.0), (root, 100.0)] {
            tree.spawn_child(
                parent,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(height);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
        }
        tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 80.0])));
        let finger = PointerId::Touch(1);
        for (phase, y) in [
            (PointerPhase::Down(PointerButton::Primary), 50.0),
            (PointerPhase::Move([0.0, -12.0]), 38.0),
            (PointerPhase::Move([0.0, -18.0]), 20.0),
        ] {
            let _ = tree.dispatch(root, phase.at(finger, [20.0, y]), Default::default());
        }
        assert_eq!(tree.scroll_offset(inner)[1], 20.0);
        assert_eq!(
            tree.scroll_offset(root)[1],
            if contain { 0.0 } else { 10.0 }
        );
        assert_eq!(
            tree.pointer_capture(finger).unwrap().target,
            if contain { inner } else { root }
        );
    }
}

#[test]
fn rounded_hit_and_transformed_custom_shape_share_pointer_routing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let circle = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.corners = Corners::all(50.0);
        }),
    );
    tree.append_child(root, circle).unwrap();
    tree.node_mut(circle)
        .and_then(|mut node| node.set_bounds(Rect::new(20.0, 30.0, 100.0, 100.0)))
        .unwrap();
    tree.set_click_action(circle, Some(ActionId(8)));
    assert_eq!(tree.hit_test(root, [21.0, 31.0]), None);
    assert_eq!(tree.hit_test(root, [70.0, 31.0]), Some(circle));
    assert_eq!(tree.hit_test(root, [70.0, 80.0]), Some(circle));
    tree.node_mut(circle)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [10.0, 10.0],
                ..Default::default()
            })
        })
        .unwrap();
    let ring =
        |id, [x, y]: [f32; 2]| id != circle || (25.0..=45.0).contains(&(x - 50.0).hypot(y - 50.0));
    let miss = [80.0, 90.0];
    let hit = [114.0, 90.0];
    assert_eq!(tree.hit_test_with(root, miss, Some(&ring)), None);
    assert_eq!(tree.hit_test_with(root, hit, Some(&ring)), Some(circle));
    let mouse = PointerId::Mouse;
    let primary = PointerButton::Primary;
    assert!(
        !tree
            .dispatch(
                root,
                PointerPhase::Down(primary).at(mouse, miss),
                fret_core::DispatchOptions {
                    hit_filter: Some(&ring),
                    ..Default::default()
                }
            )
            .consumed
    );
    for phase in [PointerPhase::Down(primary), PointerPhase::Up(primary)] {
        assert_eq!(
            tree.dispatch(
                root,
                phase.at(mouse, hit),
                fret_core::DispatchOptions {
                    hit_filter: Some(&ring),
                    ..Default::default()
                }
            )
            .target,
            Some(circle)
        );
    }
    assert_eq!(actions(&mut tree), [(circle, ActionId(8))]);
    let exclude = |_, _| false;
    tree.reconcile_pointer_hover_with_hit_filter(root, Some(&exclude));
    assert!(!tree.pseudo_state(circle).contains(PseudoState::HOVERED));
}

#[test]
fn one_pixel_divider_has_a_six_pixel_hit_band_with_identical_layout_and_paint() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(50.0);
        }),
    );
    let divider = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(1.0);
                style.height = Length::Px(30.0);
                style.margin = EdgeInsets {
                    start: Length::Px(40.0),
                    ..EdgeInsets::ZERO
                };
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let viewport = ViewportMetrics::new([100.0, 50.0]);
    let layout = |tree: &mut UiTree| tree.layout(LayoutPass::new(viewport));
    layout(&mut tree);
    let bounds = tree.bounds(divider).unwrap();
    assert_eq!((bounds.x, bounds.width), (40.0, 1.0));
    let mut text = TextLayoutCache::new();
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let original = list.commands().to_vec();
    assert_eq!(original.len(), 1);
    let at = |phase: PointerPhase| phase.at(PointerId::Mouse, [38.0, 15.0]);
    let _ = tree.dispatch(root, at(PointerPhase::Move([0.0; 2])), Default::default());
    assert!(!tree.pseudo_state(divider).contains(PseudoState::HOVERED));

    tree.clear_dirty();
    tree.node_mut(divider)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.hit_slop = EdgeInsets {
                    start: Length::Px(2.5),
                    end: Length::Px(2.5),
                    ..EdgeInsets::ZERO
                };
            })
        })
        .unwrap();
    assert!(tree.dirty_flags(divider).contains(DirtyFlags::HIT));
    assert!(!tree.dirty_flags(divider).contains(DirtyFlags::LAYOUT));
    assert!(!tree.pseudo_state(divider).contains(PseudoState::HOVERED));
    tree.reconcile_pointer_hover(root);
    assert!(tree.pseudo_state(divider).contains(PseudoState::HOVERED));
    for x in [37.5, 38.0, 40.5, 43.5] {
        assert_eq!(tree.hit_test(root, [x, 15.0]), Some(divider));
    }
    for x in [37.49, 43.51] {
        assert_eq!(tree.hit_test(root, [x, 15.0]), Some(root));
    }
    assert_ne!(tree.inspect_hit_test(root, [38.0, 15.0]), Some(divider));
    tree.set_click_action(divider, Some(ActionId(9)));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        assert_eq!(
            tree.dispatch(root, at(phase), Default::default()).target,
            Some(divider)
        );
    }
    assert_eq!(actions(&mut tree), [(divider, ActionId(9))]);
    layout(&mut tree);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(tree.bounds(divider), Some(bounds));
    assert_eq!(list.commands(), original);
}

#[test]
fn overlapping_hit_slop_uses_nearest_bounds_and_breaks_ties_in_paint_order() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 60.0, 20.0))
        .unwrap();
    let left = child(&mut tree, root, Rect::new(10.0, 0.0, 10.0, 20.0));
    let right = child(&mut tree, root, Rect::new(30.0, 0.0, 10.0, 20.0));
    for node in [left, right] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.hit_slop = EdgeInsets::all(Length::Px(14.0)))
            .unwrap();
    }
    for (x, winner) in [(18.0, left), (23.0, left), (25.0, right), (28.0, right)] {
        assert_eq!(tree.hit_test(root, [x, 10.0]), Some(winner));
    }
    assert_eq!(
        tree.hit_test_with(root, [23.0, 10.0], Some(&|id, _| id != left)),
        Some(right)
    );

    tree.set_click_action(left, Some(ActionId(12)));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let response = tree.dispatch(
            root,
            phase.at(PointerId::Mouse, [23.0, 10.0]),
            Default::default(),
        );
        assert_eq!(response.target, Some(left));
    }
    assert_eq!(actions(&mut tree), [(left, ActionId(12))]);
}

#[test]
fn hit_slop_resolves_logical_units_and_stops_at_the_ancestor_clip() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Rtl, None);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
            style.height = Length::Px(20.0);
            style.clip_children = true;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let button = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(10.0);
                style.margin.start = Length::Px(5.0);
                style.hit_slop.start = Length::Rem(0.25);
            }),
        )
        .unwrap();
    let mut viewport = ViewportMetrics::new([40.0, 20.0]);
    viewport.root_font_size = 8.0;
    tree.layout(LayoutPass::new(viewport));
    let bounds = tree.bounds(button).unwrap();
    assert_eq!(bounds, Rect::new(25.0, 0.0, 10.0, 20.0));
    assert_eq!(tree.hit_test(root, [24.0, 10.0]), None);
    assert_eq!(tree.hit_test(root, [37.0, 10.0]), Some(button));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [39.0, 10.0]),
        Default::default(),
    );
    assert!(!tree.pseudo_state(button).contains(PseudoState::HOVERED));

    viewport.root_font_size = 32.0;
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(tree.bounds(button), Some(bounds));
    assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    assert_eq!(tree.hit_test(root, [39.0, 10.0]), Some(button));
    assert_eq!(tree.hit_test(root, [41.0, 10.0]), None);
}

#[test]
fn entirely_clipped_out_item_cannot_steal_hits_with_slop() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let behind = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 20.0));
    let scroll = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 20.0));
    tree.node_mut(scroll)
        .and_then(|mut node| {
            node.edit_style(|style| {
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
                style.pointer_filter = PointerFilter::IgnoreSelf;
            })
        })
        .unwrap();
    let row = child(&mut tree, scroll, Rect::new(42.0, 0.0, 10.0, 20.0));
    tree.node_mut(row)
        .and_then(|mut node| node.edit_style(|style| style.hit_slop.start = Length::Px(10.0)))
        .unwrap();
    assert_eq!(tree.hit_test(root, [39.0, 10.0]), Some(behind));
    assert_eq!(tree.hit_test(root, [41.0, 10.0]), Some(behind));

    tree.node_mut(row)
        .and_then(|mut node| node.set_bounds(Rect::new(38.0, 0.0, 10.0, 20.0)))
        .unwrap();
    assert_eq!(tree.hit_test(root, [33.0, 10.0]), Some(row));
    assert_eq!(tree.hit_test(root, [41.0, 10.0]), Some(behind));
}

#[test]
fn read_only_ancestor_retires_only_edit_pointer_capture() {
    use fret_core::{CommitPolicy, EditPhase, PathId, WriteBinding, input::PointerCapture};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let pane = child(&mut tree, root, Rect::new(0.0, 0.0, 100.0, 40.0));
    let scrub = child(&mut tree, pane, Rect::new(0.0, 0.0, 40.0, 40.0));
    let ordinary = child(&mut tree, pane, Rect::new(50.0, 0.0, 40.0, 40.0));
    tree.set_write_bindings(
        scrub,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(1),
                commit: CommitPolicy::Session,
            },
        )],
    );
    let primary = PointerButton::Primary;
    let mouse = PointerId::Mouse;
    let pen = PointerId::Pen(1);
    let spec = |id, target, pointer_lock| PointerCapture {
        id,
        target,
        button: primary,
        pointer_lock,
        cancel_on_escape: true,
    };
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(primary).at(mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert!(tree.capture_edit_pointer(spec(mouse, scrub, true)));
    assert!(tree.capture_pointer(spec(pen, ordinary, false)));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));

    tree.set_pseudo_state(pane, PseudoState::READ_ONLY, true);
    assert!(tree.pointer_capture(mouse).is_none());
    assert_eq!(tree.pointer_capture(pen).unwrap().target, ordinary);
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.capture_edit_pointer(spec(mouse, scrub, true)));
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::SetPath {
            source,
            phase: EditPhase::Cancel,
            ..
        }] if *source == scrub
    ));
    let release = tree.dispatch(
        root,
        PointerPhase::Up(primary).at(mouse, [5.0, 5.0]),
        Default::default(),
    );
    assert!(release.consumed);
    assert_eq!(release.target, None);
}

#[test]
fn raw_pointer_lock_hides_while_controller_resize_lock_keeps_its_cursor() {
    use fret_core::{
        CursorIcon,
        input::{PointerCapture, PointerLockCursor},
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 40.0));
    tree.node_mut(target)
        .unwrap()
        .set_cursor(Some(CursorIcon::EwResize))
        .unwrap();
    let capture = PointerCapture {
        id: PointerId::Mouse,
        target,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    assert!(tree.pointer_lock_hides_cursor(capture.id));
    assert!(tree.release_pointer_capture(capture.id, target));
    assert!(tree.capture_controller_edit_pointer_with_cursor(capture, PointerLockCursor::Visible));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    assert!(!tree.pointer_lock_hides_cursor(capture.id));
    assert_eq!(tree.cursor_icon(capture.id), CursorIcon::EwResize);
    assert!(tree.release_pointer_capture(capture.id, target));
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.pointer_lock_hides_cursor(capture.id));
}

#[test]
fn a_late_release_after_pointer_cancel_does_not_reach_the_target() {
    for id in [PointerId::Touch(7), PointerId::Mouse] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let target = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 40.0));
        tree.set_event_actions(target, &[(EventKind::PointerUp, ActionId(1))]);
        let point = [5.0, 5.0];
        let primary = PointerButton::Primary;
        let down = PointerPhase::Down(primary).at(id, point);
        let up = PointerPhase::Up(primary).at(id, point);
        assert_eq!(
            tree.dispatch(root, down.clone(), Default::default()).target,
            Some(target)
        );
        assert!(
            tree.dispatch(root, InputEvent::PointerCancel { id }, Default::default())
                .consumed
        );
        let late = tree.dispatch(root, up.clone(), Default::default());
        assert!(late.consumed);
        assert_eq!(late.target, None, "{id:?}");
        assert!(tree.pending_actions().is_empty());

        assert_eq!(
            tree.dispatch(root, down, Default::default()).target,
            Some(target)
        );
        assert_eq!(
            tree.dispatch(root, up, Default::default()).target,
            Some(target)
        );
        assert_eq!(actions(&mut tree), [(target, ActionId(1))]);
    }
}

#[test]
fn touch_scroll_respects_propagation_explicit_capture_and_the_editor() {
    for mode in ["stop", "capture", "editor"] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(25.0);
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let leaf = tree
            .spawn_child(
                root,
                NodeKind::Text("editor".into()),
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(100.0);
                    style.flex_shrink = 0.0;
                    style.stop_propagation = mode == "stop";
                    style.focus_mode = fret_core::FocusMode::from(mode == "editor");
                }),
            )
            .unwrap();
        if mode == "editor" {
            tree.set_text_input(leaf, Some(Default::default()));
        }
        tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 25.0])));
        let id = PointerId::Touch(7);
        let _ = tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(id, [4.0, 21.0]),
            Default::default(),
        );
        if mode == "editor" {
            assert!(tree.is_text_editing(leaf));
        }
        if mode == "capture" {
            assert!(tree.capture_pointer(fret_core::input::PointerCapture {
                id,
                target: leaf,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: false,
            }));
        }
        let motion = tree.dispatch(
            root,
            PointerPhase::Move([0.0, -16.0]).at(id, [4.0, 5.0]),
            Default::default(),
        );
        assert_eq!(motion.target, Some(leaf), "{mode}");
        assert_eq!(tree.scroll_offset(root), [0.0; 2], "{mode}");
        assert_eq!(tree.pointer_capture(id).unwrap().target, leaf);
    }
}
