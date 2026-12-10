use std::sync::Arc;

use fret_core::{
    ActionId, ChangeSource, EventKind, InputDeviceId, InputEvent, Modifiers, NodeId, NodeKind,
    NodeStyle, PhysicalSequenceId, PointerButton, PointerId, PointerSequenceKey, RoutingEvent,
    RoutingOutcome, RoutingReason, ScrollCandidate, ScrollDecision, ScrollPhase, SurfaceMapping,
    UiAction, UiTree,
    input::{PenDynamics, PenInput, PenPhase, PenSample, PointerPhase},
    layout::{FlexDirection, LayoutPass, Length, Overflow, OverscrollBehavior, ViewportMetrics},
};
use fret_render::Rect;

fn sized(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

fn scroll_view(width: f32, height: f32, axes: [bool; 2]) -> NodeStyle {
    sized(width, height).with(|style| {
        let [x, y] = axes.map(|scrolls| {
            if scrolls {
                Overflow::Scroll
            } else {
                Overflow::Clip
            }
        });
        style.overflow_x = x;
        style.overflow_y = y;
    })
}

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
}

fn wheel(tree: &mut UiTree, root: NodeId, delta: [f32; 2]) -> bool {
    tree.dispatch(
        root,
        PointerPhase::Wheel(delta, Modifiers::default()).at(PointerId::Mouse, [15.0; 2]),
        Default::default(),
    )
    .consumed
}

#[test]
fn only_discrete_perpendicular_wheel_folds_and_two_axis_views_keep_both_axes() {
    for (axes, delta, expected) in [
        ([true, false], [0.0, 16.0], [16.0, 0.0]),
        ([false, true], [16.0, 0.0], [0.0, 16.0]),
        ([true, true], [12.0, 16.0], [12.0, 16.0]),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, scroll_view(100.0, 100.0, axes));
        tree.spawn_child(root, NodeKind::Box, sized(180.0, 180.0))
            .unwrap();
        layout(&mut tree);
        if axes != [true, true] {
            let trackpad =
                PointerPhase::TrackpadScroll(delta, Modifiers::default(), ScrollPhase::Started)
                    .at(PointerId::Mouse, [15.0; 2]);
            assert!(!tree.dispatch(root, trackpad, Default::default()).consumed);
            assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        }
        if axes == [false, true] {
            for (delta, modifiers) in [
                (
                    [0.0, 16.0],
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                ),
                (
                    [16.0, 0.0],
                    Modifiers {
                        ctrl: true,
                        ..Default::default()
                    },
                ),
            ] {
                let event = PointerPhase::Wheel(delta, modifiers).at(PointerId::Mouse, [15.0; 2]);
                assert!(!tree.dispatch(root, event, Default::default()).consumed);
                assert_eq!(tree.scroll_offset(root), [0.0; 2]);
            }
        }
        assert!(wheel(&mut tree, root, delta));
        assert_eq!(tree.scroll_offset(root), expected);
    }
}

#[test]
fn native_axis_ancestor_takes_priority_over_a_perpendicular_inner_view() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, scroll_view(100.0, 100.0, [false, true]));
    let inner = tree
        .spawn_child(root, NodeKind::Box, scroll_view(100.0, 60.0, [true, false]))
        .unwrap();
    tree.spawn_child(inner, NodeKind::Box, sized(160.0, 60.0))
        .unwrap();
    tree.spawn_child(root, NodeKind::Box, sized(100.0, 170.0))
        .unwrap();
    layout(&mut tree);

    assert!(wheel(&mut tree, root, [0.0, 16.0]));
    assert_eq!(tree.scroll_offset(inner), [0.0; 2]);
    assert_eq!(tree.scroll_offset(root), [0.0, 16.0]);
}

#[test]
fn folded_wheel_chains_or_contains_at_the_actual_target_and_reports_its_limits() {
    for (height, behavior, expected_outer, outcome) in [
        (
            60.0,
            OverscrollBehavior::Contain,
            36.0,
            RoutingOutcome::Handled,
        ),
        (
            80.0,
            OverscrollBehavior::Auto,
            16.0,
            RoutingOutcome::Handled,
        ),
        (
            80.0,
            OverscrollBehavior::Contain,
            0.0,
            RoutingOutcome::Blocked,
        ),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            scroll_view(100.0, 100.0, [false, true])
                .with(|style| style.flex_direction = FlexDirection::Column),
        );
        let bar = tree
            .spawn_child(root, NodeKind::Box, sized(100.0, 25.0))
            .unwrap();
        let inner = tree
            .spawn_child(
                root,
                NodeKind::Box,
                scroll_view(100.0, 60.0, [false, true])
                    .with(|style| style.overscroll_behavior = behavior),
            )
            .unwrap();
        tree.spawn_child(inner, NodeKind::Box, sized(100.0, height))
            .unwrap();
        tree.spawn_child(root, NodeKind::Box, sized(100.0, 155.0))
            .unwrap();
        tree.set_wheel_scroll_target(bar, Some(inner));
        layout(&mut tree);
        assert_eq!(tree.scroll_limit(root), [0.0, 140.0]);
        tree.enable_routing_trace(true);

        assert!(wheel(&mut tree, root, [36.0, 0.0]));
        assert_eq!(tree.scroll_offset(inner), [0.0, height - 60.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, expected_outer]);

        let trace = tree.take_routing_trace().unwrap();
        let [route] = trace.entries() else {
            panic!("expected one wheel route");
        };
        let contained = outcome == RoutingOutcome::Blocked;
        let inner_decision = if height > 60.0 {
            ScrollDecision::Scrolled
        } else {
            ScrollDecision::Chained
        };
        let mut candidates = vec![ScrollCandidate {
            hit: bar,
            scroll_target: inner,
            scroll_limit: [0.0, height - 60.0],
            overscroll_behavior: behavior,
            axes: [None, Some(inner_decision)],
        }];
        if !contained {
            candidates.push(ScrollCandidate {
                hit: root,
                scroll_target: root,
                scroll_limit: [0.0, 140.0],
                overscroll_behavior: OverscrollBehavior::Auto,
                axes: [None, Some(ScrollDecision::Scrolled)],
            });
        }
        assert_eq!(route.event, RoutingEvent::Wheel);
        assert_eq!(route.hit_target, Some(bar));
        assert_eq!(route.hit_path, [bar, root]);
        assert_eq!(route.scroll_candidates, candidates);
        assert_eq!(
            route.final_target,
            Some(if contained { inner } else { root })
        );
        assert_eq!(route.blocked_by, contained.then_some(inner));
        assert_eq!(
            route.reason,
            if contained {
                RoutingReason::Contained
            } else {
                RoutingReason::Scrolled
            }
        );
        assert_eq!(route.outcome, outcome);
    }
}

fn pen_target() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for (node, rect) in [
        (root, Rect::new(0.0, 0.0, 100.0, 50.0)),
        (target, Rect::new(0.0, 0.0, 40.0, 50.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(rect).unwrap();
    }
    (tree, root, target)
}

#[test]
fn pen_dynamics_and_coalesced_samples_follow_the_retained_pointer_route() {
    let (mut tree, root, stroke_target) = pen_target();
    let owner = Arc::new(());
    tree.set_authored_event_handlers(
        stroke_target,
        &[
            (EventKind::PointerDown, 1),
            (EventKind::PointerMove, 2),
            (EventKind::PointerUp, 3),
        ],
        Arc::downgrade(&owner),
    );
    let key = PointerSequenceKey {
        device: InputDeviceId(19),
        pointer: PointerId::Pen(7),
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(51),
    };
    let dynamics = PenDynamics {
        pressure: Some(0.625),
        tilt_x: Some(-20.0),
        tilt_y: Some(35.0),
        twist: Some(270.0),
        eraser: true,
    };
    let sample = |point, time_ns| PenSample {
        point,
        time_ns,
        dynamics,
    };
    let earlier = sample([44.0, 16.0], 12_000_000);
    let latest = sample([60.0, 20.0], 16_000_000);
    for (phase, sample, coalesced, handler) in [
        (
            PenPhase::Down(key.button),
            sample([20.0; 2], 8_000_000),
            vec![],
            1,
        ),
        (PenPhase::Move([40.0, 0.0]), latest, vec![earlier], 2),
        (
            PenPhase::Up(key.button),
            sample(latest.point, 20_000_000),
            vec![],
            3,
        ),
    ] {
        let pen = Arc::new(PenInput {
            id: 7,
            phase,
            sample,
            coalesced: coalesced.into(),
        });
        let response = tree.dispatch_with_pointer_sequence(
            root,
            InputEvent::Pen(pen.clone()),
            Default::default(),
            Default::default(),
            key,
        );
        assert_eq!(response.target, Some(stroke_target));
        assert_eq!(
            tree.pointer_capture_for_device(key.device, key.pointer)
                .map(|capture| capture.target),
            (!matches!(phase, PenPhase::Up(_))).then_some(stroke_target)
        );
        let events = tree.take_authored_events();
        let [(_, event)] = events.as_slice() else {
            panic!("expected one pointer handler");
        };
        assert_eq!(event.handler, handler);
        assert_eq!(event.source, stroke_target);
        assert_eq!(event.source_kind, ChangeSource::Pen);
        assert_eq!(event.pen_input(), Some(pen.as_ref()));
    }

    let ordinary = PointerPhase::Move([-40.0, 0.0]).at(key.pointer, [20.0; 2]);
    let _ = tree.dispatch_with_pointer_options(
        root,
        ordinary,
        Default::default(),
        fret_core::PointerDispatchOptions {
            device: Some(key.device),
            ..Default::default()
        },
    );
    let events = tree.take_authored_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1.pen_input(), None);
}

#[test]
fn mapped_pen_routes_logical_samples_and_measures_tap_slip_in_logical_pixels() {
    let (mut tree, root, target) = pen_target();
    let mapping = SurfaceMapping::new(
        [220.0, 120.0],
        Rect::new(10.0, 8.0, 200.0, 100.0),
        2.0,
        2.0,
        [0.0; 4],
    );
    let owner = Arc::new(());
    tree.set_authored_event_handlers(
        target,
        &[
            (EventKind::PointerDown, 1),
            (EventKind::PointerMove, 2),
            (EventKind::Click, 3),
        ],
        Arc::downgrade(&owner),
    );
    let sample = |point, time_ns| PenSample {
        point,
        time_ns,
        dynamics: PenDynamics {
            pressure: Some(0.5),
            ..Default::default()
        },
    };
    let start = [50.0, 48.0];
    let end = [55.0, 48.0];
    let past = sample([54.0, 46.0], 7);
    for (physical_phase, logical_phase, point, time_ns, coalesced, handler) in [
        (
            PenPhase::Down(PointerButton::Primary),
            PenPhase::Down(PointerButton::Primary),
            start,
            4,
            None,
            1,
        ),
        (
            PenPhase::Move([5.0, 0.0]),
            PenPhase::Move([2.5, 0.0]),
            end,
            8,
            Some(past),
            2,
        ),
        (
            PenPhase::Up(PointerButton::Primary),
            PenPhase::Up(PointerButton::Primary),
            end,
            12,
            None,
            3,
        ),
    ] {
        let packet = Arc::new(PenInput {
            id: 7,
            phase: physical_phase,
            sample: sample(point, time_ns),
            coalesced: coalesced.as_slice().into(),
        });
        let response = tree.dispatch_mapped_surface_pointer(
            root,
            mapping,
            InputEvent::Pen(packet.clone()),
            Default::default(),
        );
        assert_eq!(response.target, Some(target));
        let events = tree.take_authored_events();
        let [(_, event)] = events.as_slice() else {
            panic!("expected one event from the mapped pen");
        };
        assert_eq!(event.handler, handler);
        let routed = event.pen_input().unwrap();
        assert_eq!(routed.phase, logical_phase);
        assert_eq!(routed.sample, sample(mapping.logical_point(point), time_ns));
        assert_eq!(routed.coalesced.len(), coalesced.as_slice().len());
        if coalesced.is_some() {
            assert_eq!(routed.coalesced[0], sample([22.0, 19.0], past.time_ns));
        }
        assert_eq!(packet.sample.point, point);
    }
    assert!(tree.pointer_capture(PointerId::Pen(7)).is_none());
}

#[test]
fn stylus_tap_slip_changes_click_eligibility_without_releasing_capture_early() {
    for (excursion, movement, history_on_release, expected_click) in [
        (2.5, 2.5, false, true),
        (4.0, 4.0, false, true),
        (4.25, 4.25, false, false),
        (4.25, 0.0, false, false),
        (4.25, 0.0, true, false),
    ] {
        let (mut tree, root, target) = pen_target();
        tree.set_event_actions(
            target,
            &[
                (EventKind::PointerMove, ActionId(2)),
                (EventKind::PointerUp, ActionId(3)),
                (EventKind::Click, ActionId(1)),
            ],
        );
        let pen = PointerId::Pen(7);
        let button = PointerButton::Primary;
        let start = [18.0, 12.0];
        let end = [start[0] + movement, start[1]];
        let down = PointerPhase::Down(button).at(pen, start);
        assert_eq!(
            tree.dispatch(root, down, Default::default()).target,
            Some(target)
        );
        assert_eq!(
            tree.pointer_capture(pen).map(|capture| capture.target),
            Some(target)
        );
        let sample = |point, time_ns| PenSample {
            point,
            time_ns,
            dynamics: PenDynamics::default(),
        };
        let packet = |phase, time_ns, include_history| {
            let coalesced: Arc<[PenSample]> = if include_history {
                Arc::new([sample([start[0] + excursion, start[1]], time_ns - 1)])
            } else {
                Arc::default()
            };
            InputEvent::Pen(Arc::new(PenInput {
                id: 7,
                phase,
                sample: sample(end, time_ns),
                coalesced,
            }))
        };
        let moved = packet(
            PenPhase::Move([movement, 0.0]),
            8_000_000,
            excursion != movement && !history_on_release,
        );
        assert_eq!(
            tree.dispatch(root, moved, Default::default()).target,
            Some(target)
        );
        assert_eq!(
            tree.pointer_capture(pen).map(|capture| capture.target),
            Some(target)
        );
        assert_eq!(triggered_actions(&mut tree, target), [ActionId(2)]);

        let up = packet(PenPhase::Up(button), 12_000_000, history_on_release);
        assert_eq!(
            tree.dispatch(root, up, Default::default()).target,
            Some(target)
        );
        assert!(tree.pointer_capture(pen).is_none());
        let actions = triggered_actions(&mut tree, target);
        assert_eq!(
            actions.as_slice(),
            if expected_click {
                &[ActionId(3), ActionId(1)][..]
            } else {
                &[ActionId(3)][..]
            }
        );
    }
}

fn triggered_actions(tree: &mut UiTree, target: NodeId) -> Vec<ActionId> {
    tree.drain_actions()
        .map(|action| match action {
            UiAction::Trigger { source, action, .. } if source == target => action,
            action => panic!("unexpected action {action:?}"),
        })
        .collect()
}
