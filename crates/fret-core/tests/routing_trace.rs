use std::cell::Cell;

use fret_core::{
    ActionId, DispatchOptions, EventKind, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers,
    NodeId, NodeKind, NodeStyle, PointerButton, PointerId, RoutingEvent, RoutingOutcome,
    RoutingReason, RoutingVerdict, ScrollCandidate, ScrollDecision, ScrollPhase, UiAction, UiTree,
    behaviors::{FocusCause, Layer, LayerKind},
    input::{CaptureIntercept, CaptureRule, ControlKeys, PointerPhase},
    layout::{LayoutPass, Length, Overflow, OverscrollBehavior, ViewportMetrics},
};
use fret_render::Rect;

fn box_at(tree: &mut UiTree, parent: Option<NodeId>, bounds: Rect) -> NodeId {
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    node
}

fn key_down(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Modifiers::default()),
        repeat: false,
    }
}

#[test]
fn captured_pointer_records_the_pick_capture_and_handler_separately() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 60.0));
    let parent = box_at(&mut tree, Some(root), Rect::new(0.0, 0.0, 40.0, 60.0));
    let pressed = box_at(&mut tree, Some(parent), Rect::new(0.0, 0.0, 40.0, 60.0));
    let under_pointer = box_at(&mut tree, Some(root), Rect::new(40.0, 0.0, 60.0, 60.0));
    tree.set_event_actions(parent, &[(EventKind::PointerMove, ActionId(1))]);
    assert_eq!(
        tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [20.0, 20.0]),
            DispatchOptions::default(),
        )
        .target,
        Some(pressed)
    );
    tree.enable_routing_trace(true);
    assert_eq!(
        tree.dispatch(
            root,
            PointerPhase::Move([40.0, 0.0]).at(PointerId::Mouse, [60.0, 20.0]),
            DispatchOptions::default(),
        )
        .target,
        Some(pressed)
    );
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::Trigger { source, action: ActionId(1), .. }) if source == parent
    ));
    let trace = tree.take_routing_trace().unwrap();
    let [route] = trace.entries() else {
        panic!("expected one pointer route");
    };
    assert_eq!(route.event, RoutingEvent::Pointer);
    assert_eq!(route.hit_target, Some(under_pointer));
    assert_eq!(route.hit_path, [under_pointer, root]);
    assert_eq!(route.gesture_owner, Some(pressed));
    assert_eq!(route.final_target, Some(parent));
    assert_eq!(route.outcome, RoutingOutcome::Handled);
    assert_eq!(route.reason, RoutingReason::Routed);
    assert_eq!(route.blocked_by, None);
}

#[test]
fn pointer_release_traces_the_click_handler_even_without_an_up_handler() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 60.0);
    let root = box_at(&mut tree, None, bounds);
    let control = box_at(&mut tree, Some(root), bounds);
    let leaf = box_at(&mut tree, Some(control), bounds);
    tree.set_click_action(control, Some(ActionId(1)));
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let down = PointerPhase::Down(button).at(pointer, [20.0; 2]);
    assert_eq!(
        tree.dispatch(root, down, Default::default()).target,
        Some(leaf)
    );
    tree.enable_routing_trace(true);
    let up = PointerPhase::Up(button).at(pointer, [20.0; 2]);
    assert_eq!(
        tree.dispatch(root, up, Default::default()).target,
        Some(leaf)
    );
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::Trigger { source, action: ActionId(1), .. }) if source == control
    ));

    let trace = tree.take_routing_trace().unwrap();
    let [route] = trace.entries() else {
        panic!("expected one pointer release route");
    };
    assert_eq!(route.event, RoutingEvent::Pointer);
    assert_eq!(route.hit_path, [leaf, control, root]);
    assert_eq!(route.gesture_owner, Some(leaf));
    assert_eq!(route.final_target, Some(control));
    assert_eq!(route.reason, RoutingReason::Routed);
    assert_eq!(route.outcome, RoutingOutcome::Handled);
}

#[test]
fn capture_rule_attributes_pointer_wheel_and_key_to_the_intercepting_control() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 60.0);
    let root = box_at(&mut tree, None, bounds);
    let control = box_at(&mut tree, Some(root), bounds);
    let leaf = box_at(&mut tree, Some(control), bounds);
    tree.node_mut(leaf)
        .unwrap()
        .edit_style(|style| style.focus_mode = FocusMode::All)
        .unwrap();
    tree.set_event_actions(
        leaf,
        &[
            (EventKind::PointerDown, ActionId(1)),
            (EventKind::Wheel, ActionId(2)),
            (EventKind::KeyDown, ActionId(3)),
        ],
    );
    tree.set_capture_rules(
        control,
        &[CaptureRule {
            events: CaptureIntercept::POINTER | CaptureIntercept::WHEEL | CaptureIntercept::KEY,
            action: Some(ActionId(4)),
            stop: true,
        }],
    );
    assert!(tree.set_focus_in(root, leaf));
    tree.enable_routing_trace(true);
    for (kind, event) in [
        (
            RoutingEvent::Wheel,
            PointerPhase::Wheel([0.0, 16.0], Modifiers::default()).at(PointerId::Mouse, [20.0; 2]),
        ),
        (
            RoutingEvent::Pointer,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [20.0; 2]),
        ),
        (RoutingEvent::Key, key_down(KeyCode::Function(2))),
    ] {
        let response = tree.dispatch(root, event, DispatchOptions::default());
        assert!(response.consumed);
        assert_eq!(response.target, Some(control));
        assert_eq!(response.verdict, RoutingVerdict::Capture);
        let actions: Vec<_> = tree.drain_actions().collect();
        assert!(matches!(
            actions.as_slice(),
            [UiAction::Trigger { source, action: ActionId(4), .. }] if *source == control
        ));

        let trace = tree.take_routing_trace().unwrap();
        let [route] = trace.entries() else {
            panic!("expected one intercepted route");
        };
        assert_eq!(route.event, kind);
        assert_eq!(route.hit_target, Some(leaf));
        assert_eq!(route.hit_path, [leaf, control, root]);
        assert_eq!(route.final_target, Some(control));
        assert_eq!(route.blocked_by, Some(control));
        assert_eq!(route.reason, RoutingReason::Capture);
        assert_eq!(route.outcome, RoutingOutcome::Blocked);
        assert!(route.scroll_candidates.is_empty());
    }

    tree.set_capture_rules(control, &[]);
    tree.set_control_keys(control, ControlKeys::F2);
    let response = tree.dispatch(root, key_down(KeyCode::Function(2)), Default::default());
    assert!(response.consumed);
    assert_eq!(response.target, Some(leaf));
    assert_eq!(tree.input_control_key(), Some(control));
    assert!(tree.drain_actions().next().is_none());
    let trace = tree.take_routing_trace().unwrap();
    let [route] = trace.entries() else {
        panic!("expected one controller key route");
    };
    assert_eq!(route.event, RoutingEvent::Key);
    assert_eq!(route.hit_path, [leaf, control, root]);
    assert_eq!(route.final_target, Some(control));
    assert_eq!(route.blocked_by, None);
    assert_eq!(route.reason, RoutingReason::Routed);
    assert_eq!(route.outcome, RoutingOutcome::Handled);
}

#[test]
fn focus_trace_keeps_the_rejected_request_path_and_retained_modal_focus() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 60.0);
    let root = box_at(&mut tree, None, bounds);
    let underlay = box_at(&mut tree, Some(root), bounds);
    let outside = box_at(&mut tree, Some(underlay), bounds);
    let modal = box_at(&mut tree, Some(root), bounds);
    let inside = box_at(&mut tree, Some(modal), bounds);
    for node in [outside, inside] {
        tree.node_mut(node)
            .unwrap()
            .edit_style(|style| style.focus_mode = FocusMode::All)
            .unwrap();
    }
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(tree.set_focus_in(root, inside));
    tree.enable_routing_trace(true);
    assert!(!tree.set_focus_in(root, outside));

    let trace = tree.take_routing_trace().unwrap();
    let [route] = trace.entries() else {
        panic!("expected one focus route");
    };
    assert_eq!(route.event, RoutingEvent::Focus(FocusCause::Programmatic));
    assert_eq!(route.hit_target, Some(outside));
    assert_eq!(route.hit_path, [outside, underlay, root]);
    assert_eq!(route.final_target, Some(inside));
    assert_eq!(route.blocked_by, Some(modal));
    assert_eq!(route.reason, RoutingReason::ModalTrap);
    assert_eq!(route.outcome, RoutingOutcome::Blocked);
}

#[test]
fn keyboard_paging_traces_zero_overflow_then_actual_scroller_and_its_block() {
    let mut tree = UiTree::new();
    let box_style = |height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(height);
            style.flex_shrink = 0.0;
        })
    };
    let scroller = |height| {
        box_style(height).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.overscroll_behavior = OverscrollBehavior::Contain;
        })
    };
    let root = tree.spawn(NodeKind::Box, scroller(100.0));
    let content = tree
        .spawn_child(root, NodeKind::Box, box_style(200.0))
        .unwrap();
    let inner = tree
        .spawn_child(content, NodeKind::Box, scroller(40.0))
        .unwrap();
    let item = tree
        .spawn_child(
            inner,
            NodeKind::Box,
            box_style(40.0).with(|style| style.focus_mode = FocusMode::All),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
    assert!(tree.set_focus_in(root, item));
    tree.enable_routing_trace(true);
    let page = key_down(KeyCode::PageDown);
    for (reason, outcome, blocked_by, decision) in [
        (
            RoutingReason::Scrolled,
            RoutingOutcome::Handled,
            None,
            ScrollDecision::Scrolled,
        ),
        (
            RoutingReason::Contained,
            RoutingOutcome::Blocked,
            Some(root),
            ScrollDecision::Contained,
        ),
    ] {
        assert!(
            tree.dispatch(root, page.clone(), DispatchOptions::default())
                .consumed
        );
        assert_eq!(tree.scroll_offset(root), [0.0, 100.0]);
        let trace = tree.take_routing_trace().unwrap();
        let [route] = trace.entries() else {
            panic!("expected one key route");
        };
        assert_eq!(route.event, RoutingEvent::Key);
        assert_eq!(route.hit_target, Some(item));
        assert_eq!(route.hit_path, [item, inner, content, root]);
        assert_eq!(
            route.scroll_candidates,
            [
                ScrollCandidate {
                    hit: inner,
                    scroll_target: inner,
                    scroll_limit: [0.0; 2],
                    overscroll_behavior: OverscrollBehavior::Contain,
                    axes: [None, Some(ScrollDecision::Chained)],
                },
                ScrollCandidate {
                    hit: root,
                    scroll_target: root,
                    scroll_limit: [0.0, 100.0],
                    overscroll_behavior: OverscrollBehavior::Contain,
                    axes: [None, Some(decision)],
                },
            ]
        );
        assert_eq!(route.final_target, Some(root));
        assert_eq!(route.reason, reason);
        assert_eq!(route.outcome, outcome);
        assert_eq!(route.blocked_by, blocked_by);
    }
}

#[test]
fn warmed_dispatch_without_trace_performs_no_extra_picks_or_allocations() {
    let mut tree = UiTree::new();
    let bounds = Rect::new(0.0, 0.0, 100.0, 60.0);
    let root = box_at(&mut tree, None, bounds);
    let hit = box_at(&mut tree, Some(root), bounds);
    let visits = Cell::new(0);
    let filter = |node, _| {
        assert_eq!(node, hit);
        visits.set(visits.get() + 1);
        true
    };
    let event = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [20.0; 2]);
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    for _ in 0..2 {
        assert_eq!(
            tree.dispatch(root, event.clone(), options).target,
            Some(hit)
        );
    }
    visits.set(0);
    let measured = allocation_counter::measure(|| {
        for _ in 0..32 {
            assert_eq!(
                tree.dispatch(root, event.clone(), options).target,
                Some(hit)
            );
        }
    });
    assert_eq!(measured.count_total, 0);
    assert!(tree.routing_trace().is_none());
    // Each move picks once during dispatch and once during filtered hover reconciliation.
    assert_eq!(visits.get(), 2 * 32);
}

#[test]
fn locked_trackpad_only_picks_for_diagnostics_when_trace_is_enabled() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let hit = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(400.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
    assert_eq!(tree.scroll_limit(root), [0.0, 300.0]);
    let visits = Cell::new(0);
    let filter = |node, _| {
        assert_eq!(node, hit);
        visits.set(visits.get() + 1);
        true
    };
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    let event = |phase| {
        PointerPhase::TrackpadScroll([0.0, 1.0], Modifiers::default(), phase)
            .at(PointerId::Mouse, [20.0; 2])
    };
    assert!(
        tree.dispatch(root, event(ScrollPhase::Started), options)
            .consumed
    );
    assert!(
        tree.dispatch(root, event(ScrollPhase::Moved), options)
            .consumed
    );
    visits.set(0);
    let measured = allocation_counter::measure(|| {
        for _ in 0..32 {
            let response = tree.dispatch(root, event(ScrollPhase::Moved), options);
            assert!(response.consumed);
            assert_eq!(response.target, Some(root));
        }
    });
    assert_eq!(measured.count_total, 0);
    assert!(tree.routing_trace().is_none());
    assert_eq!(visits.get(), 32);
    assert_eq!(tree.scroll_offset(root), [0.0, 34.0]);

    tree.enable_routing_trace(true);
    visits.set(0);
    assert!(
        tree.dispatch(root, event(ScrollPhase::Moved), options)
            .consumed
    );
    assert_eq!(visits.get(), 2);
    let trace = tree.take_routing_trace().unwrap();
    let [route] = trace.entries() else {
        panic!("expected one locked trackpad route");
    };
    assert_eq!(
        route.event,
        RoutingEvent::TrackpadScroll(ScrollPhase::Moved)
    );
    assert_eq!(route.hit_path, [hit, root]);
    assert_eq!(route.gesture_owner, Some(root));
    assert_eq!(route.final_target, Some(root));
}
