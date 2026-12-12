use fret_core::input::{
    CaptureIntercept, CaptureRule, DragKindId, DragPayload, PointerCapture, PointerPhase,
    ScrollPhase,
};
use fret_core::layout::{
    LayoutPass, Length, Overflow, OverscrollBehavior, Position, ViewportMetrics,
};
use fret_core::{
    ActionId, EventKind, InputDeviceId, InputEvent, Modifiers, NodeId, NodeKind, NodeStyle,
    PhysicalSequenceId, PointerButton, PointerFilter, PointerId, ScrollSample, ScrollSourceId,
    Transform2d, UiAction, UiTree,
};
use fret_core::{
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, DrawCmd, DrawList};

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
}

fn box_size(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

fn viewport(tree: &mut UiTree, width: f32, height: f32) -> NodeId {
    tree.spawn(
        NodeKind::Box,
        box_size(width, height).with(|style| {
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    )
}

#[test]
fn wheel_and_trackpad_follow_the_hit_instead_of_an_explicit_edit_capture() {
    use fret_core::input::PointerCapture;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        box_size(200.0, 100.0)
            .with(|style| style.flex_direction = fret_core::layout::FlexDirection::Row),
    );
    let first = viewport(&mut tree, 100.0, 100.0);
    let second = viewport(&mut tree, 100.0, 100.0);
    tree.append_child(root, first).unwrap();
    tree.append_child(root, second).unwrap();
    let handle = tree
        .spawn_child(first, NodeKind::Box, box_size(100.0, 300.0))
        .unwrap();
    tree.spawn_child(second, NodeKind::Box, box_size(100.0, 300.0))
        .unwrap();
    layout(&mut tree);
    let pointer = PointerId::Mouse;
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(pointer, [20.0, 20.0]),
        Default::default(),
    );
    assert!(tree.capture_controller_edit_pointer(PointerCapture {
        id: pointer,
        button: PointerButton::Primary,
        target: handle,
        pointer_lock: false,
        cancel_on_escape: false,
    }));
    for (phase, expected) in [
        (PointerPhase::Wheel([0.0, 20.0], Modifiers::default()), 20.0),
        (
            PointerPhase::TrackpadScroll([0.0, 15.0], Modifiers::default(), ScrollPhase::Started),
            35.0,
        ),
    ] {
        assert!(
            tree.dispatch(root, phase.at(pointer, [120.0, 20.0]), Default::default())
                .consumed
        );
        assert_eq!(tree.scroll_offset(first), [0.0; 2]);
        assert_eq!(tree.scroll_offset(second), [0.0, expected]);
        assert_eq!(tree.pointer_capture(pointer).unwrap().target, handle);
    }
}

#[test]
fn precise_wheel_rebounds_on_end_outside_the_viewport_without_changing_the_offset() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 120.0, 100.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(120.0, 300.0))
        .unwrap();
    layout(&mut tree);
    let scroll = |tree: &mut UiTree, delta, phase, point| {
        tree.dispatch(
            root,
            PointerPhase::TrackpadScroll(delta, Modifiers::default(), phase)
                .at(PointerId::Mouse, point),
            Default::default(),
        )
    };

    let _ = scroll(&mut tree, [0.0; 2], ScrollPhase::Started, [20.0, 20.0]);
    assert!(scroll(&mut tree, [0.0, 24.5], ScrollPhase::Moved, [20.0, 20.0]).consumed);
    assert_eq!(tree.scroll_offset(root), [0.0, 24.5]);
    assert!(scroll(&mut tree, [0.0, 190.0], ScrollPhase::Moved, [20.0, 20.0]).consumed);
    assert_eq!(tree.scroll_offset(root), [0.0, 200.0]);
    let stretched = tree.visual_bounds(content).unwrap().y;
    assert!(stretched < -200.0);
    assert!(!tree.has_active_animations());
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.visual_bounds(content).unwrap().y, stretched);

    assert!(scroll(&mut tree, [0.0; 2], ScrollPhase::Ended, [180.0, 190.0]).consumed);
    assert!(tree.tick_animations(0.04));
    assert!((stretched..-200.0).contains(&tree.visual_bounds(content).unwrap().y));
    let _ = tree.tick_animations(1.0);
    assert_eq!(tree.visual_bounds(content).unwrap().y, -200.0);
    assert_eq!(tree.scroll_offset(root), [0.0, 200.0]);
    assert!(!tree.has_active_animations());
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
}

#[test]
fn a_zero_delta_tick_after_catch_up_advances_wheel_motion_exactly_once() {
    let sample = |split| {
        let mut tree = UiTree::new();
        let root = viewport(&mut tree, 120.0, 100.0);
        tree.spawn_child(root, NodeKind::Box, box_size(120.0, 300.0))
            .unwrap();
        layout(&mut tree);
        tree.set_wheel_glide(root, true);
        assert!(
            tree.dispatch(
                root,
                PointerPhase::Wheel([0.0, 80.0], Modifiers::default())
                    .at(PointerId::Mouse, [20.0, 20.0]),
                Default::default()
            )
            .consumed
        );
        if split {
            let _ = tree.catch_up_animations(0.125, 0.0);
            assert_eq!(tree.scroll_offset(root)[1], 0.0);
            assert!(tree.tick_animations_domains_for_frame(1, 0.0, 0.0));
        } else {
            assert!(tree.tick_animations_domains_for_frame(1, 0.125, 0.0));
        }
        let offset = tree.scroll_offset(root)[1];
        assert!((0.0..80.0).contains(&offset) && offset > 0.0);
        let _ = tree.tick_animations_domains_for_frame(1, 0.125, 0.0);
        assert_eq!(tree.scroll_offset(root)[1], offset);
        offset
    };
    assert_eq!(sample(true), sample(false));
}

#[test]
fn trackpad_phases_without_usable_deltas_skip_wheel_actions_and_capture_rules() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, box_size(120.0, 100.0));
    tree.set_event_actions(root, &[(EventKind::Wheel, ActionId(1))]);
    tree.set_capture_rules(
        root,
        &[CaptureRule {
            events: CaptureIntercept::WHEEL,
            action: Some(ActionId(2)),
            stop: false,
        }],
    );
    layout(&mut tree);
    let send = |tree: &mut UiTree, phase: PointerPhase| {
        tree.dispatch(
            root,
            phase.at(PointerId::Mouse, [10.0, 10.0]),
            Default::default(),
        )
    };
    for (delta, phase) in [
        ([0.0; 2], ScrollPhase::Started),
        ([0.0; 2], ScrollPhase::Ended),
        ([0.0, 15.0], ScrollPhase::Cancelled),
        ([0.0, f32::NAN], ScrollPhase::Moved),
    ] {
        let _ = send(
            &mut tree,
            PointerPhase::TrackpadScroll(delta, Modifiers::default(), phase),
        );
        assert!(tree.pending_actions().is_empty());
    }
    let _ = send(
        &mut tree,
        PointerPhase::TrackpadScroll([0.0, 12.0], Modifiers::default(), ScrollPhase::Ended),
    );
    let actions: Vec<_> = tree
        .drain_actions()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            other => panic!("unexpected action {other:?}"),
        })
        .collect();
    assert_eq!(actions, [ActionId(2), ActionId(1)]);
}

#[test]
fn wheel_over_a_sibling_track_uses_the_viewport_without_moving_the_track() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, box_size(114.0, 100.0));
    let view = tree
        .spawn_child(
            root,
            NodeKind::Box,
            box_size(100.0, 100.0).with(|style| style.overflow_y = Overflow::Scroll),
        )
        .unwrap();
    let content = tree
        .spawn_child(view, NodeKind::Box, box_size(100.0, 200.0))
        .unwrap();
    let track = tree
        .spawn_child(root, NodeKind::Box, box_size(14.0, 100.0))
        .unwrap();
    tree.set_wheel_scroll_target(track, Some(view));
    layout(&mut tree);
    let track_bounds = tree.visual_bounds(track).unwrap();
    let point = [track_bounds.x + 7.0, 20.0];
    let discrete =
        PointerPhase::Wheel([0.0, 90.0], Modifiers::default()).at(PointerId::Mouse, point);
    assert!(
        tree.dispatch(root, discrete.clone(), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(view), [0.0, 90.0]);
    let precise =
        PointerPhase::TrackpadScroll([0.0, 25.0], Modifiers::default(), ScrollPhase::Moved)
            .at(PointerId::Mouse, point);
    assert!(tree.dispatch(root, precise, Default::default()).consumed);
    assert_eq!(tree.scroll_offset(view), [0.0, 100.0]);
    assert!(tree.visual_bounds(content).unwrap().y < -100.0);
    assert_eq!(tree.visual_bounds(track), Some(track_bounds));

    assert!(tree.remove_subtree(view));
    assert!(!tree.dispatch(root, discrete, Default::default()).consumed);
}

fn nested_viewports(behavior: OverscrollBehavior) -> (UiTree, NodeId, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 145.0, 100.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(145.0, 300.0))
        .unwrap();
    let inner = tree
        .spawn_child(
            content,
            NodeKind::Box,
            box_size(120.0, 70.0).with(|style| {
                style.overflow_y = Overflow::Scroll;
                style.overscroll_behavior = behavior;
            }),
        )
        .unwrap();
    let row = tree
        .spawn_child(inner, NodeKind::Box, box_size(120.0, 100.0))
        .unwrap();
    layout(&mut tree);
    (tree, root, inner, row)
}

fn capture_near_edge(
    tree: &mut UiTree,
    root: NodeId,
    target: NodeId,
    pointer: PointerId,
    point: [f32; 2],
) {
    let button = PointerButton::Primary;
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(button).at(pointer, [20.0, 20.0]),
        Default::default(),
    );
    assert!(tree.capture_pointer(PointerCapture {
        id: pointer,
        button,
        target,
        pointer_lock: false,
        cancel_on_escape: false,
    }));
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([0.0; 2]).at(pointer, point),
        Default::default(),
    );
}

#[test]
fn edge_scroll_cannot_take_a_live_trackpad_lease_but_can_write_the_free_axis() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 100.0);
    let row = tree
        .spawn_child(root, NodeKind::Box, box_size(300.0, 300.0))
        .unwrap();
    layout(&mut tree);
    capture_near_edge(&mut tree, root, row, PointerId::Mouse, [96.0; 2]);
    let scroll = ScrollSample {
        source: ScrollSourceId {
            device: InputDeviceId(7),
            pointer: PointerId::Mouse,
            sequence: PhysicalSequenceId(2),
        },
        phase: ScrollPhase::Started,
        delta: [0.0, 12.0],
        point: [20.0; 2],
        time_ns: 100_000_000,
    };
    assert!(tree.dispatch_scroll_sample(root, scroll).consumed);
    let vertical = tree.scroll_write_lease(root, 1).unwrap();
    assert_eq!(tree.scroll_write_lease(root, 0), None);

    assert!(tree.tick_animations(0.04));
    let horizontal = tree.scroll_write_lease(root, 0).unwrap();
    assert!(tree.scroll_offset(root)[0] > 0.0);
    assert_eq!(tree.scroll_offset(root)[1], 12.0);
    assert_eq!(tree.scroll_write_lease(root, 1), Some(vertical));
    assert!(tree.tick_animations(0.04));
    assert_eq!(tree.scroll_write_lease(root, 0), Some(horizontal));
    assert_eq!(tree.scroll_offset(root)[1], 12.0);

    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [96.0; 2]),
        Default::default(),
    );
    assert_eq!(tree.scroll_write_lease(root, 0), None);
    assert_eq!(tree.scroll_write_lease(root, 1), Some(vertical));
}

#[test]
fn edge_scroll_routes_only_the_unused_delta_past_an_inner_viewport() {
    for behavior in [OverscrollBehavior::Auto, OverscrollBehavior::Contain] {
        let (mut tree, root, inner, row) = nested_viewports(behavior);
        assert!(tree.set_scroll_offset(inner, [0.0, 25.0]));
        capture_near_edge(&mut tree, root, row, PointerId::Mouse, [20.0, 68.0]);

        assert!(tree.tick_animations(0.05));
        assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
        assert!(tree.scroll_write_lease(inner, 1).is_some());
        let expected = if behavior == OverscrollBehavior::Auto {
            28.0
        } else {
            0.0
        };
        assert!((tree.scroll_offset(root)[1] - expected).abs() < 0.001);
        assert_eq!(tree.scroll_write_lease(root, 1).is_some(), expected != 0.0);

        let _ = tree.dispatch(
            root,
            InputEvent::PointerLeave {
                id: PointerId::Mouse,
            },
            Default::default(),
        );
        assert_eq!(tree.scroll_write_lease(inner, 1), None);
        assert_eq!(tree.scroll_write_lease(root, 1), None);
    }
}

#[test]
fn ending_one_edge_scroll_capture_leaves_the_other_capture_lease_live() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 100.0);
    let row = tree
        .spawn_child(root, NodeKind::Box, box_size(300.0, 300.0))
        .unwrap();
    layout(&mut tree);
    let ray = PointerId::Ray(7);
    capture_near_edge(&mut tree, root, row, PointerId::Mouse, [96.0, 50.0]);
    capture_near_edge(&mut tree, root, row, ray, [50.0, 96.0]);
    assert!(tree.tick_animations(0.04));
    assert!(tree.scroll_write_lease(root, 0).is_some());
    let vertical = tree.scroll_write_lease(root, 1).unwrap();

    let _ = tree.dispatch(
        root,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_write_lease(root, 0), None);
    assert_eq!(tree.scroll_write_lease(root, 1), Some(vertical));
    let before = tree.scroll_offset(root);
    assert!(tree.tick_animations(0.04));
    assert_eq!(tree.scroll_offset(root)[0], before[0]);
    assert!(tree.scroll_offset(root)[1] > before[1]);
    assert!(tree.release_pointer_capture(ray, row));
    assert_eq!(tree.scroll_write_lease(root, 1), None);
}

#[test]
fn transfer_edge_scroll_retires_its_lease_on_leave_and_cancel() {
    let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Auto);
    let pointer = PointerId::Mouse;
    let point = [20.0, 68.0];
    tree.set_drag_source(row, Some(DragPayload::new(DragKindId(1), 2)));
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(pointer, [20.0; 2]),
        Default::default(),
    );
    let movement = PointerPhase::Move([0.0, 48.0]).at(pointer, point);
    let _ = tree.dispatch(root, movement.clone(), Default::default());
    assert!(tree.drag_session().is_some());
    assert!(tree.tick_animations(0.01));
    let first = tree.scroll_write_lease(inner, 1).unwrap();

    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: pointer },
        Default::default(),
    );
    assert_eq!(tree.scroll_write_lease(inner, 1), None);
    assert!(tree.drag_session().is_some());

    let _ = tree.dispatch(root, movement, Default::default());
    assert!(tree.tick_animations(0.01));
    assert_ne!(tree.scroll_write_lease(inner, 1).unwrap(), first);
    let _ = tree.dispatch(
        root,
        InputEvent::PointerCancel { id: pointer },
        Default::default(),
    );
    assert_eq!(tree.scroll_write_lease(inner, 1), None);
    assert!(tree.drag_session().is_none());
}

fn trackpad(phase: ScrollPhase, delta: f32, point: [f32; 2]) -> InputEvent {
    PointerPhase::TrackpadScroll([0.0, delta], Modifiers::default(), phase)
        .at(PointerId::Mouse, point)
}

#[test]
fn wheel_chains_through_nested_viewports_and_implied_trackpad_bounce_settles() {
    let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Auto);
    let wheel =
        PointerPhase::Wheel([0.0, 45.0], Modifiers::default()).at(PointerId::Mouse, [20.0, 20.0]);
    assert!(tree.dispatch(root, wheel, Default::default()).consumed);
    assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 15.0]);
    assert_eq!(tree.visual_bounds(row).unwrap().y, -45.0);
    let content = tree.parent(inner).unwrap();
    assert!(tree.set_scroll_offset(root, [0.0, 200.0]));
    assert!(
        tree.dispatch(
            root,
            trackpad(ScrollPhase::Moved, 25.0, [20.0, 20.0]),
            Default::default()
        )
        .consumed
    );
    assert!(tree.visual_bounds(content).unwrap().y < -200.0);
    let _ = tree.tick_animations(1.0);
    assert_eq!(tree.visual_bounds(content).unwrap().y, -200.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn trackpad_chains_unused_delta_to_the_outer_viewport_without_rehit() {
    for (initial_phase, reduced) in [(ScrollPhase::Started, false), (ScrollPhase::Moved, true)] {
        let (mut tree, root, inner, _) = nested_viewports(OverscrollBehavior::Auto);
        tree.set_reduced_motion(reduced);
        for (phase, delta, point) in [
            (initial_phase, 24.0, [20.0, 20.0]),
            (ScrollPhase::Moved, 20.0, [20.0, 20.0]),
            (ScrollPhase::Moved, 25.0, [130.0, 20.0]),
        ] {
            let response = tree.dispatch(root, trackpad(phase, delta, point), Default::default());
            assert!(response.consumed);
        }
        assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, 39.0]);

        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Ended, 0.0, [160.0, 20.0]),
            Default::default(),
        );
        let _ = tree.tick_animations(1.0);
        assert!(!tree.has_active_animations());
    }
}

#[test]
fn trackpad_at_the_inner_boundary_chooses_the_outer_viewport_unless_contained() {
    for (behavior, expected) in [
        (OverscrollBehavior::Auto, 24.0),
        (OverscrollBehavior::Contain, 0.0),
    ] {
        let (mut tree, root, inner, _) = nested_viewports(behavior);
        let point = [20.0, 20.0];
        for (phase, delta) in [
            (ScrollPhase::Started, 0.0),
            (ScrollPhase::Moved, 30.0),
            (ScrollPhase::Ended, 0.0),
            (ScrollPhase::Started, 0.0),
            (ScrollPhase::Moved, 24.0),
        ] {
            let _ = tree.dispatch(root, trackpad(phase, delta, point), Default::default());
        }
        assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, expected]);
    }
}

#[test]
fn trackpad_reacquires_after_cancel_blur_and_unavailable_target() {
    for change in [
        "cancel",
        "pointer-cancel",
        "discrete-wheel",
        "animation-idle",
        "input-idle",
        "blur",
        "remove",
        "hide",
        "stop-scrolling",
    ] {
        let (mut tree, root, inner, _) = nested_viewports(OverscrollBehavior::Auto);
        let point = [20.0, 20.0];
        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Started, 30.0, point),
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(inner)[1], 30.0);
        match change {
            "cancel" => {
                let _ = tree.dispatch(
                    root,
                    trackpad(ScrollPhase::Cancelled, 90.0, point),
                    Default::default(),
                );
            }
            "pointer-cancel" => {
                let _ = tree.dispatch(
                    root,
                    InputEvent::PointerCancel {
                        id: PointerId::Mouse,
                    },
                    Default::default(),
                );
            }
            "discrete-wheel" => {
                let _ = tree.dispatch(
                    root,
                    PointerPhase::Wheel([0.0, 1.0], Modifiers::default())
                        .at(PointerId::Mouse, point),
                    Default::default(),
                );
            }
            "animation-idle" => {
                let _ = tree.tick_animations(2.1);
            }
            "input-idle" => {
                let _ = tree.tick_caret(2.1);
            }
            "blur" => {
                let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
                let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
            }
            "remove" => assert!(tree.remove_subtree(inner)),
            "hide" => tree
                .node_mut(inner)
                .unwrap()
                .edit_style(|style| style.display = fret_core::layout::Display::None)
                .unwrap(),
            "stop-scrolling" => tree
                .node_mut(inner)
                .unwrap()
                .edit_style(|style| style.overflow_y = Overflow::Visible)
                .unwrap(),
            _ => unreachable!(),
        }
        layout(&mut tree);
        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Moved, 12.0, point),
            Default::default(),
        );
        let retired = matches!(change, "remove" | "hide" | "stop-scrolling");
        let expected = if retired {
            0.0
        } else if change == "discrete-wheel" {
            13.0
        } else {
            12.0
        };
        assert_eq!(tree.scroll_offset(root), [0.0, expected], "{change}");
        if retired {
            let _ = tree.dispatch(
                root,
                trackpad(ScrollPhase::Ended, 12.0, point),
                Default::default(),
            );
            assert_eq!(tree.scroll_offset(root), [0.0; 2], "{change}");
            tree.tick_caret(0.2);
            let _ = tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 12.0, point),
                Default::default(),
            );
            assert_eq!(tree.scroll_offset(root), [0.0, 12.0], "{change}");
        }
    }
}

#[test]
fn locked_trackpad_runs_ancestor_wheel_captures_before_scrolling() {
    let (mut tree, root, inner, _) = nested_viewports(OverscrollBehavior::Auto);
    for (phase, stop, expected) in [
        (ScrollPhase::Started, false, 8.0),
        (ScrollPhase::Moved, false, 16.0),
        (ScrollPhase::Moved, true, 16.0),
    ] {
        tree.set_capture_rules(
            root,
            &[CaptureRule {
                events: CaptureIntercept::WHEEL,
                action: Some(ActionId(42)),
                stop,
            }],
        );
        let point = if phase == ScrollPhase::Started {
            [20.0, 20.0]
        } else {
            [130.0, 20.0]
        };
        let response = tree.dispatch(root, trackpad(phase, 8.0, point), Default::default());
        assert!(response.consumed);
        if phase == ScrollPhase::Moved {
            assert_eq!(response.target, Some(if stop { root } else { inner }));
        }
        assert_eq!(tree.scroll_offset(inner)[1], expected);
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        let actions: Vec<_> = tree.drain_actions().collect();
        assert!(matches!(
            actions.as_slice(),
            [UiAction::Trigger {
                action: ActionId(42),
                ..
            }]
        ));
    }
}

#[test]
fn diagonal_trackpad_prefers_the_dominant_axis_before_a_minor_axis_child() {
    for (delta, reduced, expected, child) in [
        ([1.0, 24.0], false, [0.0, 24.0], [0.0, 0.0]),
        ([24.0, 1.0], false, [0.0, 0.0], [24.0, 0.0]),
        ([1.0, -24.0], false, [0.0, 0.0], [0.0, 0.0]),
        ([1.0, -24.0], true, [0.0, 0.0], [1.0, 0.0]),
    ] {
        let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Auto);
        tree.node_mut(inner)
            .unwrap()
            .edit_style(|style| {
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Clip;
            })
            .unwrap();
        tree.node_mut(row)
            .unwrap()
            .edit_style(|style| style.width = Length::Px(200.0))
            .unwrap();
        tree.set_reduced_motion(reduced);
        layout(&mut tree);
        let response = tree.dispatch(
            root,
            PointerPhase::TrackpadScroll(delta, Modifiers::default(), ScrollPhase::Started)
                .at(PointerId::Mouse, [20.0, 20.0]),
            Default::default(),
        );
        assert!(response.consumed);
        assert_eq!(tree.scroll_offset(root), expected);
        assert_eq!(tree.scroll_offset(inner), child);
    }
}

#[test]
fn locked_trackpad_yields_when_its_axis_has_no_scroll_range_left() {
    for (behavior, expected) in [
        (OverscrollBehavior::Auto, 15.0),
        (OverscrollBehavior::Contain, 15.0),
    ] {
        let (mut tree, root, inner, row) = nested_viewports(behavior);
        let point = [20.0, 20.0];
        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Started, 20.0, point),
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(inner)[1], 20.0);
        tree.node_mut(row)
            .unwrap()
            .edit_style(|style| style.height = Length::Px(60.0))
            .unwrap();
        layout(&mut tree);
        assert_eq!(tree.scroll_limit(inner), [0.0; 2]);
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 15.0, [180.0, 150.0]),
                Default::default(),
            )
            .consumed
        );
        assert_eq!(tree.scroll_offset(root)[1], expected);
        assert_eq!(tree.scroll_offset(inner), [0.0; 2]);
    }
}

#[test]
fn trackpad_lock_releases_to_ancestor_when_orthogonal_range_is_zero() {
    let (mut tree, outer, inner) = cross_axis_viewports();
    tree.node_mut(inner)
        .unwrap()
        .edit_style(|style| style.overflow_y = Overflow::Scroll)
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(inner), [100.0, 0.0]);
    let point = [20.0, 20.0];
    let start =
        PointerPhase::TrackpadScroll([12.0, 0.0], Modifiers::default(), ScrollPhase::Started)
            .at(PointerId::Mouse, point);
    assert!(tree.dispatch(outer, start, Default::default()).consumed);
    assert!(
        tree.dispatch(
            outer,
            trackpad(ScrollPhase::Moved, 15.0, point),
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.scroll_offset(inner), [12.0, 0.0]);
    assert_eq!(tree.scroll_offset(outer), [0.0, 15.0]);
}

#[test]
fn locked_trackpad_trace_separates_geometry_from_ownership_and_containment() {
    use fret_core::{RoutingReason, ScrollDecision};

    for (behavior, reason, decision) in [
        (
            OverscrollBehavior::Auto,
            RoutingReason::Scrolled,
            ScrollDecision::Scrolled,
        ),
        (
            OverscrollBehavior::Contain,
            RoutingReason::Contained,
            ScrollDecision::Contained,
        ),
    ] {
        let (mut tree, root, inner, _) = nested_viewports(behavior);
        tree.set_reduced_motion(true);
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Started, 30.0, [20.0, 20.0]),
                Default::default()
            )
            .consumed
        );
        let outside = [135.0, 25.0];
        let hit = tree.hit_test(root, outside).unwrap();
        assert_ne!(hit, inner);
        tree.enable_routing_trace(true);
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 8.0, outside),
                Default::default()
            )
            .consumed
        );
        let trace = tree.take_routing_trace().unwrap();
        let [route] = trace.entries() else {
            panic!("expected one route")
        };
        assert_eq!(route.hit_target, Some(hit));
        assert_eq!(route.hit_path.first(), Some(&hit));
        assert!(!route.hit_path.contains(&inner));
        assert_eq!(route.gesture_owner, Some(inner));
        let expected_target = if behavior == OverscrollBehavior::Auto {
            root
        } else {
            inner
        };
        assert_eq!(route.final_target, Some(expected_target));
        assert_eq!(route.reason, reason);
        assert!(
            route
                .scroll_candidates
                .iter()
                .any(|candidate| candidate.axes[1] == Some(decision))
        );
    }
}

#[test]
fn reduced_motion_edge_only_consumes_a_new_trackpad_gesture_when_contained() {
    for behavior in [OverscrollBehavior::Auto, OverscrollBehavior::Contain] {
        let (mut tree, root, _, _) = nested_viewports(behavior);
        tree.set_reduced_motion(true);
        assert!(tree.set_scroll_offset(root, [0.0, 200.0]));
        tree.node_mut(root)
            .unwrap()
            .edit_style(|style| style.overscroll_behavior = behavior)
            .unwrap();
        let response = tree.dispatch(
            root,
            trackpad(ScrollPhase::Started, 18.0, [130.0, 20.0]),
            Default::default(),
        );
        assert_eq!(response.consumed, behavior == OverscrollBehavior::Contain);
        assert_eq!(tree.scroll_offset(root)[1], 200.0);
    }
}

#[test]
fn stationary_locked_trackpad_at_an_edge_preserves_the_hover_cursor() {
    use fret_core::CursorIcon;

    let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Auto);
    tree.set_reduced_motion(true);
    tree.node_mut(row)
        .unwrap()
        .edit_style(|style| style.cursor = Some(CursorIcon::Pointer))
        .unwrap();
    let point = [20.0, 20.0];
    for (phase, delta) in [(ScrollPhase::Started, 30.0), (ScrollPhase::Moved, 10.0)] {
        assert!(
            tree.dispatch(root, trackpad(phase, delta, point), Default::default())
                .consumed
        );
        assert_eq!(tree.scroll_offset(inner)[1], 30.0);
        assert_eq!(tree.cursor_icon(PointerId::Mouse), CursorIcon::Pointer);
    }
}

#[test]
fn rotated_inner_scroller_claims_a_mapped_touch_before_its_horizontal_parent() {
    use fret_core::layout::RootSizing;
    use fret_core::{UiScalePolicy, UiScaleSnap};

    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 160.0, 100.0);
    let inner = tree
        .spawn_child(
            root,
            NodeKind::Box,
            box_size(80.0, 80.0).with(|s| {
                s.overflow_y = Overflow::Scroll;
                s.flex_direction = fret_core::layout::FlexDirection::Column;
            }),
        )
        .unwrap();
    tree.spawn_child(inner, NodeKind::Box, box_size(80.0, 300.0))
        .unwrap();
    tree.spawn_child(root, NodeKind::Box, box_size(240.0, 300.0))
        .unwrap();
    tree.node_mut(inner)
        .unwrap()
        .set_transform(Transform2d {
            rotation: -std::f32::consts::FRAC_PI_2,
            ..Default::default()
        })
        .unwrap();
    let mapping = UiScalePolicy::NativeDpi.resolve(
        [320.0, 200.0],
        2.0,
        1.0,
        UiScaleSnap::Continuous,
        Default::default(),
    );
    tree.layout(
        LayoutPass::new(mapping.into())
            .for_root(root, RootSizing::Surface)
            .with_mapping(mapping),
    );
    assert!(tree.scroll_limit(root)[0] >= 100.0);
    assert_eq!(tree.scroll_limit(inner), [0.0, 220.0]);
    // A leftward drag could advance the parent or the rotated child's local Y axis.
    let press = PointerPhase::Down(PointerButton::Primary);
    let touch = PointerId::Touch(7);
    let dispatch = |tree: &mut UiTree, phase: PointerPhase, point| {
        tree.dispatch_mapped_surface_pointer(
            root,
            mapping,
            phase.at(touch, point),
            Default::default(),
        )
    };
    assert!(dispatch(&mut tree, press, [120.0, 80.0]).consumed);
    let response = dispatch(&mut tree, PointerPhase::Move([-40.0, 0.0]), [80.0, 80.0]);
    assert_eq!(response.target, Some(inner));
    assert_eq!(tree.scroll_offset(inner), [0.0, 20.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 0.0]);
    let _ = dispatch(&mut tree, PointerPhase::Move([-20.0, 0.0]), [60.0, 80.0]);
    assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
    let release = PointerPhase::Up(PointerButton::Primary);
    assert!(dispatch(&mut tree, release, [60.0, 80.0]).consumed);
    assert!(tree.tick_animations(0.03));
    assert!(tree.scroll_offset(inner)[1] > 30.0);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);

    assert!(tree.set_scroll_offset(inner, [0.0, 1.0]));
    assert!(dispatch(&mut tree, press, [120.0, 80.0]).consumed);
    let response = dispatch(&mut tree, PointerPhase::Move([0.0, -40.0]), [120.0, 40.0]);
    assert_eq!(response.target, Some(root));
    assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    assert_eq!(tree.scroll_offset(inner), [0.0, 1.0]);
}

#[test]
fn column_reverse_uses_negative_offsets_for_wheel_drag_inertia_and_reveal() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 60.0, 80.0);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|s| s.flex_direction = fret_core::layout::FlexDirection::ColumnReverse)
        .unwrap();
    tree.spawn_child(root, NodeKind::Box, box_size(60.0, 80.0))
        .unwrap();
    let end = tree
        .spawn_child(root, NodeKind::Box, box_size(60.0, 80.0))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(root), [0.0, -80.0]);
    assert_eq!(tree.visual_bounds(end).unwrap().y, -80.0);
    let wheel =
        PointerPhase::Wheel([0.0, -25.0], Modifiers::default()).at(PointerId::Mouse, [8.0, 20.0]);
    assert!(tree.dispatch(root, wheel, Default::default()).consumed);
    assert_eq!(tree.scroll_offset(root), [0.0, -25.0]);

    assert!(tree.set_scroll_offset(root, [0.0; 2]));
    swipe(&mut tree, root, &[20.0, 35.0, 55.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, -35.0]);
    assert!(tree.tick_animations(0.03));
    assert!((-80.0..-35.0).contains(&tree.scroll_offset(root)[1]));

    assert!(tree.set_scroll_offset(root, [0.0; 2]));
    assert!(tree.scroll_into_view(root, end));
    assert_eq!(tree.scroll_offset(root), [0.0, -80.0]);
    assert_eq!(tree.visual_bounds(end).unwrap().y, 0.0);
    assert!(tree.set_scroll_offset(root, [0.0; 2]));
    assert!(tree.set_scroll_offset(root, [0.0, -120.0]));
    assert_eq!(tree.scroll_offset(root), [0.0, -80.0]);
}

#[test]
fn shrinking_content_and_growing_viewport_reclamp_existing_scroll() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 50.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(250.0, 400.0))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(root), [150.0, 350.0]);
    assert!(tree.set_scroll_offset(root, [300.0, 380.0]));
    assert_eq!(tree.scroll_offset(root), [150.0, 350.0]);

    tree.node_mut(content)
        .and_then(|mut node| node.set_style(box_size(110.0, 120.0)))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_offset(root), [10.0, 70.0]);
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.height = Length::Px(140.0)))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_offset(root), [10.0, 0.0]);
    assert_eq!(tree.visual_bounds(content).unwrap().y, 0.0);
}

#[test]
fn scroll_into_view_only_affects_the_supplied_surface() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 50.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 300.0))
        .unwrap();
    let item = tree
        .spawn_child(
            content,
            NodeKind::Box,
            box_size(40.0, 20.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.top = Length::Px(160.0);
            }),
        )
        .unwrap();
    let other = viewport(&mut tree, 100.0, 50.0);
    layout(&mut tree);
    assert!(!tree.scroll_into_view(other, item));
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert!(tree.scroll_into_view(root, item));
    assert_eq!(tree.scroll_offset(root), [0.0, 130.0]);
    assert_eq!(tree.visual_bounds(item).unwrap().y, 30.0);
    assert!(!tree.scroll_into_view(root, item));
}

#[test]
fn focusing_uses_signed_scroll_margin_without_accepting_negative_padding_or_hit_slop() {
    for (margin, expected) in [(-8.0, 0.0), (0.0, 4.0), (8.0, 12.0)] {
        let mut tree = UiTree::new();
        let root = viewport(&mut tree, 100.0, 50.0);
        tree.node_mut(root)
            .unwrap()
            .edit_style(|style| style.scroll_padding.bottom = Length::Px(-10.0))
            .unwrap();
        let content = tree
            .spawn_child(root, NodeKind::Box, box_size(100.0, 100.0))
            .unwrap();
        let item = tree
            .spawn_child(
                content,
                NodeKind::Box,
                box_size(20.0, 20.0).with(|style| {
                    style.position = Position::Absolute;
                    style.inset.top = Length::Px(34.0);
                    style.scroll_margin.bottom = Length::Px(margin);
                    style.focus_mode = fret_core::FocusMode::All;
                    style.hit_slop = fret_core::layout::EdgeInsets {
                        left: Some(Length::Px(-8.0)),
                        ..Default::default()
                    };
                }),
            )
            .unwrap();
        layout(&mut tree);
        assert_eq!(tree.hit_test(root, [1.0, 40.0]), Some(item));
        assert!(tree.set_focus_in(root, item));
        assert_eq!(tree.scroll_offset(root), [0.0, expected]);
    }
}

#[test]
fn exhausted_contained_scroll_consumes_wheel_and_shift_wheel_moves_horizontal_axis() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 70.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 300.0))
        .unwrap();
    let inner = tree
        .spawn_child(
            content,
            NodeKind::Box,
            box_size(90.0, 50.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
                style.overscroll_behavior = OverscrollBehavior::Contain;
            }),
        )
        .unwrap();
    tree.spawn_child(inner, NodeKind::Box, box_size(200.0, 100.0))
        .unwrap();
    layout(&mut tree);
    assert!(tree.set_scroll_offset(inner, [0.0, 50.0]));
    let wheel = |delta, shift| {
        PointerPhase::Wheel(
            delta,
            Modifiers {
                shift,
                ..Default::default()
            },
        )
        .at(PointerId::Mouse, [10.0, 10.0])
    };
    assert!(
        tree.dispatch(root, wheel([0.0, 25.0], false), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert!(
        tree.dispatch(root, wheel([0.0, 25.0], true), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(inner), [25.0, 50.0]);
    tree.node_mut(inner)
        .and_then(|mut node| {
            node.edit_style(|style| style.overscroll_behavior = OverscrollBehavior::Auto)
        })
        .unwrap();
    assert!(tree.set_scroll_offset(inner, [25.0, 40.0]));
    assert!(
        tree.dispatch(root, wheel([0.0, 25.0], false), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(inner), [25.0, 50.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 15.0]);
}

#[test]
fn horizontal_clip_keeps_vertical_overflow_in_the_draw_and_hit_paths() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        box_size(100.0, 35.0).with(|style| {
            style.overflow_x = Overflow::Scroll;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            box_size(200.0, 90.0).with(|style| {
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(root), [100.0, 0.0]);
    assert!(tree.set_scroll_offset(root, [10.0, 70.0]));
    assert_eq!(tree.scroll_offset(root), [10.0, 0.0]);
    assert_eq!(tree.hit_test(root, [10.0, 60.0]), Some(child));
    assert_eq!(tree.hit_test(root, [105.0, 50.0]), None);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|command| {
        matches!(command, DrawCmd::PushClip(fret_render::ClipShape::Box(clip)) if clip.resolve(None).contains([10.0, 60.0]) && !clip.resolve(None).contains([105.0, 60.0]) && !clip.bounds.contains(10.0, 60.0))
    }));
}

#[test]
fn translated_scroll_clip_culls_quads_in_surface_space() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 50.0);
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 180.0))
        .unwrap();
    let mut row = |top, background| {
        tree.spawn_child(
            content,
            NodeKind::Box,
            box_size(20.0, 10.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.top = Length::Px(top);
                style.background = background;
            }),
        )
        .unwrap()
    };
    let first = row(50.0, Color::WHITE);
    let second = row(110.0, Color::BLACK);
    layout(&mut tree);
    let translate = |x, y| Transform2d {
        translate: [x, y],
        ..Default::default()
    };
    tree.node_mut(root)
        .and_then(|mut node| node.set_transform(translate(12.0, 8.0)))
        .unwrap();
    tree.node_mut(content)
        .and_then(|mut node| node.set_transform(translate(0.0, 20.0)))
        .unwrap();
    assert!(tree.set_scroll_offset(root, [0.0, 60.0]));

    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let painted =
        |tree: &UiTree, text: &mut TextLayoutCache, paint: &mut PaintCache, list: &mut DrawList| {
            extract_draw_list(tree, root, text, paint, 1.0, list);
            assert!(list.is_balanced());
            list.commands()
                .iter()
                .filter_map(|command| match command {
                    DrawCmd::SdfQuad { fill, .. } => Some(*fill),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
    assert_eq!(
        painted(&tree, &mut text, &mut paint, &mut list),
        [Color::WHITE]
    );

    tree.node_mut(first)
        .and_then(|mut node| node.set_transform(translate(0.0, 60.0)))
        .unwrap();
    tree.node_mut(second)
        .and_then(|mut node| node.set_transform(translate(0.0, -60.0)))
        .unwrap();
    assert_eq!(
        painted(&tree, &mut text, &mut paint, &mut list),
        [Color::BLACK]
    );
}

fn swipe(tree: &mut UiTree, root: NodeId, points: &[f32]) {
    let id = PointerId::Touch(1);
    let button = PointerButton::Primary;
    let start = points[0];
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(button).at(id, [8.0, start]),
            Default::default()
        )
        .consumed
    );
    for pair in points.windows(2) {
        let _ = tree.tick_caret(0.016);
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0, pair[1] - pair[0]]).at(id, [8.0, pair[1]]),
            Default::default(),
        );
    }
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(button).at(id, [8.0, *points.last().unwrap()]),
        Default::default(),
    );
}

#[test]
fn touch_scroll_uses_slop_then_decays_and_springs_back_without_exposing_invalid_offsets() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 60.0);
    let child = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 400.0))
        .unwrap();
    layout(&mut tree);
    swipe(&mut tree, root, &[40.0, 34.0]);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert!(!tree.has_active_animations());
    swipe(&mut tree, root, &[55.0, 40.0, 20.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 35.0]);
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.03));
    assert!(tree.scroll_offset(root)[1] > 35.0);
    let _ = tree.tick_animations(2.0);
    assert!(!tree.has_active_animations());

    let limit = tree.scroll_limit(root);
    let _ = tree.set_scroll_offset(root, limit);
    swipe(&mut tree, root, &[50.0, 25.0]);
    assert_eq!(tree.scroll_offset(root), limit);
    let at_release = tree.visual_bounds(child).unwrap().y;
    assert!(at_release < -limit[1]);
    assert!(tree.tick_animations(0.06));
    let intermediate = tree.visual_bounds(child).unwrap().y;
    assert!(at_release < intermediate && intermediate < -limit[1]);
    for _ in 0..100 {
        let _ = tree.tick_animations(0.016);
    }
    assert_eq!(tree.visual_bounds(child).unwrap().y, -limit[1]);
    assert!(!tree.has_active_animations());

    tree.set_reduced_motion(true);
    assert!(tree.set_scroll_offset(root, [0.0; 2]));
    swipe(&mut tree, root, &[55.0, 40.0, 20.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 35.0]);
    assert!(!tree.has_active_animations());
}

#[test]
fn min_max_and_aspect_ratio_size_boxes_through_taffy() {
    let mut tree = UiTree::new();
    let min = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(
        tree.node_mut(min)
            .is_ok_and(|mut node| node.apply_property("width", &Length::Px(30.0).into()))
    );
    assert!(
        tree.node_mut(min)
            .is_ok_and(|mut node| node.apply_property("min-width", &Length::Rem(2.5).into()))
    );
    assert!(
        tree.node_mut(min)
            .is_ok_and(|mut node| node.apply_property("min-height", &Length::Px(18.0).into()))
    );
    let max = tree.spawn(NodeKind::Box, box_size(180.0, 20.0));
    assert!(
        tree.node_mut(max)
            .is_ok_and(|mut node| node.apply_property("max-width", &Length::Vw(50.0).into()))
    );
    let ratio = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(
        tree.node_mut(ratio)
            .is_ok_and(|mut node| node.apply_property("width", &Length::Px(180.0).into()))
    );
    assert!(
        tree.node_mut(ratio)
            .is_ok_and(|mut node| node.apply_property("aspect-ratio", &2.0.into()))
    );
    let vertical = tree.spawn(
        NodeKind::Box,
        box_size(40.0, 90.0).with(|style| style.max_height = Length::Px(32.0)),
    );
    layout(&mut tree);
    let min = tree.bounds(min).unwrap();
    assert_eq!((min.width, min.height), (40.0, 18.0));
    assert_eq!(tree.bounds(max).unwrap().width, 100.0);
    let ratio = tree.bounds(ratio).unwrap();
    assert_eq!((ratio.width, ratio.height), (180.0, 90.0));
    assert_eq!(tree.bounds(vertical).unwrap().height, 32.0);
}

#[test]
fn wheel_without_a_scrollable_hit_can_pass_through() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, box_size(40.0, 30.0));
    layout(&mut tree);
    let response = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, 10.0],
            modifiers: Modifiers::default(),
            point: [5.0, 5.0],
        },
        Default::default(),
    );
    assert!(!response.consumed);
}

#[test]
fn stop_children_pass_wheel_and_trackpad_to_enabled_scroll_ancestors() {
    for disabled in [false, true] {
        let mut tree = UiTree::new();
        let root = viewport(&mut tree, 100.0, 60.0);
        let card = tree
            .spawn_child(root, NodeKind::Box, box_size(100.0, 150.0))
            .unwrap();
        let button = tree
            .spawn_child(
                card,
                NodeKind::Box,
                box_size(100.0, 100.0).with(|style| style.pointer_filter = PointerFilter::Stop),
            )
            .unwrap();
        tree.set_control_activation(button, true);
        tree.set_pseudo_state(card, fret_core::PseudoState::DISABLED, disabled);
        layout(&mut tree);

        let point = [10.0, 20.0];
        let wheel = PointerPhase::Wheel([0.0, 15.0], Modifiers::default());
        assert_eq!(tree.hit_test(root, point), Some(button));
        assert!(
            tree.dispatch(root, wheel.at(PointerId::Mouse, point), Default::default())
                .consumed
        );
        assert_eq!(tree.scroll_offset(root), [0.0, 15.0], "disabled={disabled}");
        for (phase, delta) in [
            (ScrollPhase::Started, 10.0),
            (ScrollPhase::Moved, 15.0),
            (ScrollPhase::Ended, 0.0),
        ] {
            let _ = tree.dispatch(root, trackpad(phase, delta, point), Default::default());
        }
        assert_eq!(tree.scroll_offset(root), [0.0, 40.0], "disabled={disabled}");
    }
}

fn cross_axis_viewports() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        box_size(100.0, 60.0).with(|style| style.overflow_y = Overflow::Scroll),
    );
    let content = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 120.0))
        .unwrap();
    let horizontal = tree
        .spawn_child(
            content,
            NodeKind::Box,
            box_size(100.0, 60.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
            }),
        )
        .unwrap();
    tree.spawn_child(horizontal, NodeKind::Box, box_size(200.0, 60.0))
        .unwrap();
    layout(&mut tree);
    (tree, root, horizontal)
}

#[test]
fn vertical_wheel_falls_back_to_horizontal_only_after_native_vertical_scroll() {
    let (mut tree, root, horizontal) = cross_axis_viewports();
    let point = [10.0, 10.0];
    let wheel = PointerPhase::Wheel([0.0, 20.0], Modifiers::default()).at(PointerId::Mouse, point);
    assert!(
        tree.dispatch(root, wheel.clone(), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    assert_eq!(tree.scroll_offset(horizontal), [0.0; 2]);

    assert!(tree.set_scroll_offset(root, [0.0, 0.0]));
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.overflow_y = Overflow::Visible)
        .unwrap();
    layout(&mut tree);
    assert!(tree.dispatch(root, wheel, Default::default()).consumed);
    assert_eq!(tree.scroll_offset(horizontal), [20.0, 0.0]);

    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let scroll = PointerPhase::TrackpadScroll([0.1, 15.0], shift, ScrollPhase::Started);
    assert!(
        tree.dispatch(root, scroll.at(PointerId::Mouse, point), Default::default())
            .consumed
    );
    assert_eq!(tree.scroll_offset(horizontal), [35.0, 0.0]);
}

#[test]
fn folded_wheel_resolves_each_horizontal_viewports_inline_direction() {
    use fret_core::layout::LayoutDirection;

    let mut tree = UiTree::new();
    let outer = tree.spawn(
        NodeKind::Box,
        box_size(100.0, 60.0).with(|style| style.overflow_x = Overflow::Scroll),
    );
    let content = tree
        .spawn_child(outer, NodeKind::Box, box_size(200.0, 60.0))
        .unwrap();
    let inner = tree
        .spawn_child(
            content,
            NodeKind::Box,
            box_size(100.0, 60.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.direction = LayoutDirection::Rtl;
            }),
        )
        .unwrap();
    tree.spawn_child(inner, NodeKind::Box, box_size(120.0, 60.0))
        .unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(inner), [-20.0, 0.0]);
    assert_eq!(tree.scroll_offset(inner), [0.0; 2]);

    let wheel = PointerPhase::Wheel([0.0, 35.0], Modifiers::default());
    assert!(
        tree.dispatch(
            outer,
            wheel.at(PointerId::Mouse, [10.0, 10.0]),
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.scroll_offset(inner), [-20.0, 0.0]);
    assert_eq!(tree.scroll_offset(outer), [15.0, 0.0]);
}

#[test]
fn toggling_shift_retargets_a_live_trackpad_gesture_between_scroll_axes() {
    let (mut tree, vertical, horizontal) = cross_axis_viewports();
    let point = [20.0, 30.0];
    for (phase, shift, horizontal_offset, vertical_offset) in [
        (ScrollPhase::Started, false, 0.0, 10.0),
        (ScrollPhase::Moved, true, 10.0, 10.0),
        (ScrollPhase::Moved, true, 20.0, 10.0),
        (ScrollPhase::Moved, false, 20.0, 20.0),
    ] {
        let scroll = PointerPhase::TrackpadScroll(
            [if shift { 0.1 } else { 0.0 }, 10.0],
            Modifiers {
                shift,
                ..Default::default()
            },
            phase,
        );
        let response = tree.dispatch(
            vertical,
            scroll.at(PointerId::Mouse, point),
            Default::default(),
        );
        assert!(response.consumed);
        assert_eq!(tree.scroll_offset(horizontal), [horizontal_offset, 0.0]);
        assert_eq!(tree.scroll_offset(vertical), [0.0, vertical_offset]);
    }
}

#[test]
fn disabled_descendant_does_not_swallow_scroll_gestures() {
    use fret_core::{ActionId, CueId, CueTrigger, EventKind, PseudoState, input::CueSpec};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, box_size(100.0, 60.0));
    let scroll = viewport(&mut tree, 100.0, 60.0);
    tree.append_child(root, scroll).unwrap();
    let child = tree
        .spawn_child(scroll, NodeKind::Box, box_size(100.0, 400.0))
        .unwrap();
    tree.set_pseudo_state(child, PseudoState::DISABLED, true);
    for node in [root, scroll, child] {
        tree.set_event_actions(
            node,
            &[
                (EventKind::PointerDown, ActionId(1)),
                (EventKind::PointerEnter, ActionId(2)),
                (EventKind::PointerMove, ActionId(3)),
                (EventKind::PointerUp, ActionId(4)),
                (EventKind::Click, ActionId(5)),
            ],
        );
        for trigger in [CueTrigger::Hover, CueTrigger::Click] {
            tree.set_cue(
                node,
                trigger,
                Some(CueSpec {
                    param: None,
                    cue: CueId("unexpected".into()),
                    haptic: Default::default(),
                }),
            );
        }
    }
    layout(&mut tree);
    assert_eq!(tree.hit_test(root, [8.0, 40.0]), Some(child));
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Wheel([0.0, 15.0], Modifiers::default())
                .at(PointerId::Mouse, [8.0, 40.0]),
            Default::default()
        )
        .consumed
    );
    let primary = PointerButton::Primary;
    for (finger, end, offset, scroll_target) in
        [(1, 52.0, 15.0, None), (2, 32.0, 38.0, Some(scroll))]
    {
        let id = PointerId::Touch(finger);
        for (phase, y, target) in [
            (PointerPhase::Down(primary), 55.0, Some(child)),
            (PointerPhase::Move([0.0, -2.0]), 53.0, None),
            (PointerPhase::Move([0.0, end - 53.0]), end, scroll_target),
            (PointerPhase::Up(primary), end, None),
        ] {
            let response = tree.dispatch(root, phase.at(id, [8.0, y]), Default::default());
            assert!(response.consumed, "{phase:?}");
            assert_eq!(response.target, target, "{phase:?}");
            for node in [root, scroll, child] {
                assert!(
                    !tree
                        .pseudo_state(node)
                        .intersects(PseudoState::ACTIVE | PseudoState::HOVERED),
                    "{node:?} received interaction state from {phase:?}"
                );
            }
            assert_eq!(tree.pointer_press_count(id), None, "{phase:?}");
            assert!(!tree.has_input_output(), "{phase:?}");
        }
        assert!(tree.pointer_capture(id).is_none());
        assert_eq!(tree.scroll_offset(scroll), [0.0, offset]);
    }
    assert!(
        !tree.has_active_animations(),
        "slop crossing alone creates no flick"
    );
    assert!(!tree.tick_animations(0.07));
    assert_eq!(tree.scroll_offset(scroll), [0.0, 38.0]);
}

#[test]
fn touch_overscroll_holds_on_zero_delta_and_unwinds_before_reverse_scroll() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 100.0, 60.0);
    let child = tree
        .spawn_child(root, NodeKind::Box, box_size(100.0, 300.0))
        .unwrap();
    layout(&mut tree);
    let id = PointerId::Touch(5);
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(id, [8.0, 20.0]),
        Default::default(),
    );
    let step = |tree: &mut UiTree, dy, y| {
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0, dy]).at(id, [8.0, y]),
            Default::default(),
        );
        tree.visual_bounds(child).unwrap().y
    };
    let displaced = step(&mut tree, 20.0, 40.0);
    assert!(displaced > 5.0);
    assert_eq!(step(&mut tree, 0.0, 40.0), displaced);
    assert!((step(&mut tree, -2.0, 38.0) - (displaced - 2.0)).abs() < 0.001);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    let reverse = step(&mut tree, -10.0, 28.0);
    assert!(reverse < 0.0 && (reverse - (displaced - 12.0)).abs() < 0.001);
    assert_eq!(tree.scroll_offset(root)[1], -reverse);
}

#[test]
fn reveal_skips_hidden_nodes_and_preserves_motion_on_other_axes() {
    use fret_core::layout::Display;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        box_size(100.0, 60.0).with(|s| s.overflow_y = Overflow::Scroll),
    );
    let child = tree
        .spawn_child(root, NodeKind::Box, box_size(200.0, 300.0))
        .unwrap();
    let item = tree
        .spawn_child(
            child,
            NodeKind::Box,
            box_size(20.0, 15.0).with(|s| {
                s.position = Position::Absolute;
                s.inset.left = Some(Length::Px(140.0));
                s.inset.top = Length::Px(35.0);
            }),
        )
        .unwrap();
    layout(&mut tree);
    swipe(&mut tree, root, &[45.0, 30.0, 20.0]);
    assert_eq!(tree.scroll_offset(root), [0.0, 25.0]);
    assert!(tree.has_active_animations());
    assert!(!tree.scroll_into_view(root, item));
    assert!(tree.has_active_animations());
    tree.node_mut(item)
        .and_then(|mut node| {
            node.edit_style(|s| {
                s.inset.top = Length::Px(200.0);
            })
        })
        .unwrap();
    layout(&mut tree);
    tree.node_mut(item)
        .and_then(|mut node| node.edit_style(|s| s.display = Display::None))
        .unwrap();
    assert!(!tree.scroll_into_view(root, item));
    tree.node_mut(item)
        .and_then(|mut node| node.edit_style(|s| s.display = Display::Flex))
        .unwrap();
    tree.node_mut(item)
        .and_then(|mut node| {
            node.set_semantics(Some(
                fret_core::semantics::SemanticsNode::default()
                    .with(|s| s.flags.insert(fret_core::semantics::SemanticsFlags::HIDDEN)),
            ))
        })
        .unwrap();
    assert!(!tree.scroll_into_view(root, item));
}

#[test]
fn wheel_and_trackpad_pass_through_every_nonoverflowing_scroller() {
    let mut tree = UiTree::new();
    let root = viewport(&mut tree, 180.0, 420.0);
    let content = tree
        .spawn_child(
            root,
            NodeKind::Box,
            box_size(180.0, 700.0).with(|style| {
                style.flex_direction = fret_core::layout::FlexDirection::Column;
            }),
        )
        .unwrap();
    let children = [OverscrollBehavior::Contain, OverscrollBehavior::Auto].map(|behavior| {
        let inner = tree
            .spawn_child(
                content,
                NodeKind::Box,
                box_size(160.0, 104.0).with(|style| {
                    style.overflow_y = Overflow::Scroll;
                    style.overscroll_behavior = behavior;
                }),
            )
            .unwrap();
        let row = tree
            .spawn_child(inner, NodeKind::Box, box_size(150.0, 20.0))
            .unwrap();
        (inner, row)
    });
    tree.layout(LayoutPass::new(ViewportMetrics::new([180.0, 420.0])));
    for (inner, row) in children {
        assert_eq!(tree.scroll_limit(inner), [0.0; 2]);
        for target in [inner, row] {
            for phase in [
                PointerPhase::Wheel([0.0, 3.0], Modifiers::default()),
                PointerPhase::TrackpadScroll(
                    [0.0, 3.0],
                    Modifiers::default(),
                    ScrollPhase::Started,
                ),
            ] {
                let rect = tree.visual_bounds(target).unwrap();
                let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
                let before = tree.scroll_offset(root)[1];
                let response =
                    tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default());
                assert!(response.consumed, "{target:?} {phase:?} at {point:?}");
                assert_eq!(
                    tree.scroll_offset(root)[1],
                    before + 3.0,
                    "{target:?} {phase:?}"
                );
                assert_eq!(tree.scroll_offset(inner), [0.0; 2]);
                let _ = tree.dispatch(
                    root,
                    trackpad(ScrollPhase::Ended, 0.0, point),
                    Default::default(),
                );
            }
        }
    }
}

#[test]
fn trackpad_start_over_outer_viewport_survives_moving_into_inner_viewport() {
    for start_delta in [0.0, 5.0] {
        let (mut tree, root, inner, _) = nested_viewports(OverscrollBehavior::Auto);
        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Started, start_delta, [135.0, 25.0]),
            Default::default(),
        );
        let response = tree.dispatch(
            root,
            trackpad(ScrollPhase::Moved, 8.0, [20.0, 25.0]),
            Default::default(),
        );
        assert!(response.consumed);
        assert_eq!(tree.scroll_offset(root), [0.0, start_delta + 8.0]);
        assert_eq!(tree.scroll_offset(inner), [0.0; 2]);
    }
}

#[test]
fn nonoverflowing_popup_tombstones_phased_wheel_through_momentum_handoff() {
    use fret_core::behaviors::{Layer, LayerKind};

    for kind in [LayerKind::Modal, LayerKind::Popover, LayerKind::Menu] {
        for terminal in [ScrollPhase::Ended, ScrollPhase::Cancelled] {
            let (mut tree, root, _, _) = nested_viewports(OverscrollBehavior::Auto);
            let popup = tree
                .spawn_child(root, NodeKind::Box, box_size(90.0, 80.0))
                .unwrap();
            tree.open_layer(root, Layer::new(popup, kind)).unwrap();
            layout(&mut tree);
            let rect = tree.visual_bounds(popup).unwrap();
            let inside = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
            assert_eq!(tree.hit_test(root, inside), Some(popup));
            assert_eq!(tree.scroll_limit(popup), [0.0; 2]);
            let wheel = PointerPhase::Wheel([0.0, 11.0], Modifiers::default());
            assert!(
                tree.dispatch(root, wheel.at(PointerId::Mouse, inside), Default::default())
                    .consumed
            );
            let _ = tree.dispatch(
                root,
                trackpad(ScrollPhase::Started, 13.0, inside),
                Default::default(),
            );
            let outside = [135.0, 25.0];
            assert!(
                tree.dispatch(
                    root,
                    trackpad(ScrollPhase::Moved, 5.0, outside),
                    Default::default()
                )
                .consumed
            );
            assert!(tree.close_layer(popup));
            layout(&mut tree);
            let _ = tree.tick_animations(3.0);
            for phase in [ScrollPhase::Moved, ScrollPhase::Moved, terminal] {
                assert!(
                    tree.dispatch(root, trackpad(phase, 9.0, outside), Default::default())
                        .consumed
                );
                assert_eq!(tree.scroll_offset(root), [0.0; 2]);
            }
            if terminal == ScrollPhase::Ended {
                tree.tick_caret(0.03);
                assert!(
                    tree.dispatch(
                        root,
                        trackpad(ScrollPhase::Moved, 6.0, outside),
                        Default::default()
                    )
                    .consumed
                );
                assert_eq!(tree.scroll_offset(root), [0.0; 2]);
                tree.tick_caret(0.2);
            }
            let _ = tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 7.0, outside),
                Default::default(),
            );
            assert_eq!(tree.scroll_offset(root), [0.0, 7.0]);
        }
    }
}

#[test]
fn nonoverflowing_overlay_keeps_a_long_trackpad_gesture_off_the_background() {
    use fret_core::behaviors::{Layer, LayerKind};

    let (mut tree, root, _, _) = nested_viewports(OverscrollBehavior::Auto);
    let popup = tree
        .spawn_child(root, NodeKind::Box, box_size(90.0, 80.0))
        .unwrap();
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    layout(&mut tree);
    let rect = tree.visual_bounds(popup).unwrap();
    let inside = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    let outside = [135.0, 25.0];
    assert_eq!(tree.hit_test(root, inside), Some(popup));
    assert_eq!(tree.scroll_limit(popup), [0.0; 2]);
    assert!(
        tree.dispatch(
            root,
            trackpad(ScrollPhase::Started, 8.0, inside),
            Default::default()
        )
        .consumed
    );
    for delta in [8.0, 0.0, 8.0, 8.0, 8.0] {
        tree.tick_caret(0.6);
        let _ = tree.tick_animations(0.6);
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, delta, inside),
                Default::default()
            )
            .consumed
        );
    }
    assert!(tree.input_time() > 2.0);
    assert!(
        tree.dispatch(
            root,
            trackpad(ScrollPhase::Moved, 12.0, outside),
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
}

#[test]
fn closing_overlay_after_ended_keeps_only_the_short_momentum_handoff() {
    use fret_core::behaviors::{Layer, LayerKind};

    for overflow in [false, true] {
        let (mut tree, root, _, _) = nested_viewports(OverscrollBehavior::Auto);
        let popup = viewport(&mut tree, 90.0, 80.0);
        tree.append_child(root, popup).unwrap();
        if overflow {
            tree.spawn_child(popup, NodeKind::Box, box_size(90.0, 180.0))
                .unwrap();
        }
        tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
            .unwrap();
        layout(&mut tree);
        let rect = tree.visual_bounds(popup).unwrap();
        let inside = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        let outside = [135.0, 25.0];
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Started, 8.0, inside),
                Default::default()
            )
            .consumed
        );
        let _ = tree.dispatch(
            root,
            trackpad(ScrollPhase::Ended, 0.0, outside),
            Default::default(),
        );
        assert!(tree.close_layer(popup));
        layout(&mut tree);
        assert!(tree.has_retired_wheel_gesture(root, PointerId::Mouse));
        let _ = tree.tick_caret(0.119);
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 10.0, [outside[0] + 1.0, outside[1]]),
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        let _ = tree.tick_caret(0.121);
        assert!(!tree.has_retired_wheel_gesture(root, PointerId::Mouse));
        assert!(
            tree.dispatch(
                root,
                trackpad(ScrollPhase::Moved, 7.0, outside),
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.scroll_offset(root), [0.0, 7.0]);
    }
}

#[test]
fn a_blurred_panes_overlay_owns_the_raw_momentum_tail_even_with_shift() {
    use fret_core::behaviors::{Layer, LayerKind};

    for blur in [false, true] {
        let (mut tree, root, _, _) = nested_viewports(OverscrollBehavior::Auto);
        let popup = viewport(&mut tree, 90.0, 80.0);
        tree.append_child(root, popup).unwrap();
        tree.open_layer(
            root,
            Layer::new(popup, LayerKind::Popover).with(|layer| {
                layer.dismiss_on_escape = true;
                layer.dismiss_on_blur = true;
            }),
        )
        .unwrap();
        layout(&mut tree);
        let rect = tree.visual_bounds(popup).unwrap();
        let point = [rect.x + 5.0, rect.y + 5.0];
        for (phase, delta) in [(ScrollPhase::Started, 8.0), (ScrollPhase::Ended, 0.0)] {
            let _ = tree.dispatch(root, trackpad(phase, delta, point), Default::default());
        }
        let dismiss = if blur {
            InputEvent::WindowFocus(false)
        } else {
            InputEvent::KeyDown {
                stroke: fret_core::KeyStroke::logical(
                    fret_core::KeyCode::Escape,
                    Modifiers::default(),
                ),
                repeat: false,
            }
        };
        let _ = tree.dispatch(root, dismiss, Default::default());
        assert!(!tree.layers().contains(popup));
        let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
        let tail = PointerPhase::TrackpadScroll(
            [0.0, 10.0],
            Modifiers {
                shift: true,
                ..Default::default()
            },
            ScrollPhase::Moved,
        );
        assert!(
            tree.dispatch(root, tail.at(PointerId::Mouse, point), Default::default())
                .consumed
        );
        assert!(tree.has_retired_wheel_gesture(root, PointerId::Mouse));
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    }
}

#[test]
fn retired_menu_keeps_implied_scroll_and_momentum_off_the_page_until_a_new_gesture() {
    use fret_core::behaviors::{Layer, LayerKind};

    for overflowing in [false, true] {
        for (restart, delta, moved, idle) in [
            (ScrollPhase::Started, 5.0, false, 0.0),
            (ScrollPhase::Moved, 5.0, true, 0.0),
            (ScrollPhase::Moved, -5.0, false, 0.0),
            (ScrollPhase::Moved, 5.0, false, 0.2),
        ] {
            let mut tree = UiTree::new();
            let root = viewport(&mut tree, 200.0, 200.0);
            tree.spawn_child(root, NodeKind::Box, box_size(200.0, 350.0))
                .unwrap();
            let popup = viewport(&mut tree, 90.0, 80.0);
            if overflowing {
                tree.spawn_child(popup, NodeKind::Box, box_size(90.0, 180.0))
                    .unwrap();
            }
            tree.open_layer(root, Layer::new(popup, LayerKind::Menu))
                .unwrap();
            layout(&mut tree);
            assert!(tree.set_scroll_offset(root, [0.0, 20.0]));
            let rect = tree.visual_bounds(popup).unwrap();
            let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
            let send = |tree: &mut UiTree, phase, delta, point| {
                tree.dispatch(root, trackpad(phase, delta, point), Default::default())
            };
            assert!(send(&mut tree, ScrollPhase::Moved, 9.0, point).consumed);
            assert_eq!(
                tree.scroll_offset(popup)[1],
                if overflowing { 9.0 } else { 0.0 }
            );
            assert!(tree.retire_layer(popup));
            for (phase, delta) in [
                (ScrollPhase::Moved, 7.0),
                (ScrollPhase::Ended, 0.0),
                (ScrollPhase::Moved, 3.0),
            ] {
                tree.tick_caret(0.03);
                assert!(send(&mut tree, phase, delta, point).consumed);
                assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
            }
            tree.tick_caret(idle);
            let point = if moved {
                [point[0] + 3.0, point[1]]
            } else {
                point
            };
            assert!(send(&mut tree, restart, delta, point).consumed);
            assert_eq!(tree.scroll_offset(root), [0.0, 20.0 + delta]);
        }
    }
}

#[test]
fn control_wheel_uses_explicit_handlers_without_default_scrolling() {
    let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Contain);
    let modifiers = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    for phase in [
        PointerPhase::Wheel([0.0, 15.0], modifiers),
        PointerPhase::TrackpadScroll([0.0, 15.0], modifiers, ScrollPhase::Started),
        PointerPhase::TrackpadScroll([0.0, 15.0], modifiers, ScrollPhase::Moved),
    ] {
        let event = phase.at(PointerId::Mouse, [20.0, 20.0]);
        tree.set_event_actions(row, &[]);
        assert!(
            !tree
                .dispatch(root, event.clone(), Default::default())
                .consumed
        );
        tree.set_event_actions(row, &[(EventKind::Wheel, ActionId(17))]);
        assert!(tree.dispatch(root, event, Default::default()).consumed);
        assert!(matches!(
            tree.drain_actions().next(),
            Some(UiAction::Trigger {
                action: ActionId(17),
                ..
            })
        ));
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        assert_eq!(tree.scroll_offset(inner), [0.0; 2]);
    }
}

#[test]
fn routing_trace_reports_the_exact_wheel_path_without_allocations_when_disabled() {
    use fret_core::{RoutingEvent, RoutingOutcome, RoutingReason, ScrollCandidate, ScrollDecision};

    let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Contain);
    let content = tree.parent(inner).unwrap();
    assert!(tree.set_scroll_offset(inner, [0.0, 30.0]));
    let wheel =
        PointerPhase::Wheel([0.0, 8.0], Modifiers::default()).at(PointerId::Mouse, [20.0, 20.0]);
    assert!(
        tree.dispatch(root, wheel.clone(), Default::default())
            .consumed
    );
    assert!(tree.routing_trace().is_none());
    let measured = allocation_counter::measure(|| {
        for _ in 0..64 {
            assert!(
                tree.dispatch(root, wheel.clone(), Default::default())
                    .consumed
            );
        }
    });
    assert_eq!(measured.count_total, 0);

    tree.enable_routing_trace(true);
    assert!(tree.dispatch(root, wheel, Default::default()).consumed);
    let trace = tree.take_routing_trace().unwrap();
    let [record] = trace.entries() else {
        panic!("expected one wheel record");
    };
    assert_eq!(record.event, RoutingEvent::Wheel);
    assert_eq!(record.hit_target, Some(row));
    assert_eq!(record.hit_path, [row, inner, content, root]);
    assert_eq!(
        record.scroll_candidates,
        [ScrollCandidate {
            hit: inner,
            scroll_target: inner,
            scroll_limit: [0.0, 30.0],
            overscroll_behavior: OverscrollBehavior::Contain,
            axes: [None, Some(ScrollDecision::Contained)],
        }]
    );
    assert_eq!(record.outcome, RoutingOutcome::Blocked);
    assert_eq!(record.blocked_by, Some(inner));
    assert_eq!(record.final_target, Some(inner));
    assert_eq!(record.reason, RoutingReason::Contained);
    assert!(tree.routing_trace().unwrap().entries().is_empty());
    tree.enable_routing_trace(false);
    assert!(tree.take_routing_trace().is_none());
}

#[test]
fn keyboard_paging_skips_contained_axis_without_overflow() {
    use fret_core::{KeyCode, KeyStroke, NavDirection};

    for overflow in [false, true] {
        let (mut tree, root, inner, row) = nested_viewports(OverscrollBehavior::Contain);
        tree.node_mut(inner)
            .unwrap()
            .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
            .unwrap();
        if !overflow {
            tree.node_mut(row)
                .unwrap()
                .edit_style(|style| style.height = Length::Px(70.0))
                .unwrap();
        }
        layout(&mut tree);
        assert!(tree.set_focus_in(root, inner));
        assert_eq!(
            tree.scroll_limit(inner)[1],
            if overflow { 30.0 } else { 0.0 }
        );
        for (key, expected_outer) in [
            (KeyCode::PageDown, 100.0),
            (KeyCode::End, 200.0),
            (KeyCode::PageUp, 100.0),
            (KeyCode::Home, 0.0),
            (KeyCode::Space, 100.0),
            (KeyCode::Arrow(NavDirection::Down), 140.0),
            (KeyCode::Arrow(NavDirection::Up), 100.0),
            (KeyCode::Home, 0.0),
        ] {
            assert!(
                tree.dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(key, Modifiers::default()),
                        repeat: false
                    },
                    Default::default()
                )
                .consumed
            );
            assert_eq!(
                tree.scroll_offset(root)[1],
                if overflow { 0.0 } else { expected_outer }
            );
        }
    }
}
