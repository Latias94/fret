use super::common::mouse;

use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, ClipboardIntent, DispatchOptions, EventKind,
    FocusMode, GamepadAxis, InputEvent, InputResponse, InputRoutePolicy, KeyCode, KeyStroke,
    Modifiers, NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerFilter, PointerId,
    PseudoState, RoutingVerdict, ScrollPhase, SeatId, ShortcutPlatform, UiAction, UiTree,
    behaviors::{
        FocusScope, Layer, LayerKind, NavNeighbors, NavTarget, Placement, PlacementSide, SpatialNav,
    },
    input::{DragKindId, DragPayload, PointerPhase, SafeCorridor},
    layout::{LayoutPass, Length, Overflow, ViewportMetrics},
};
use fret_render::Rect;
use std::time::Duration;

fn box_at(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect, mode: FocusMode) -> NodeId {
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = mode;
            style.width = Length::Px(rect.width);
            style.height = Length::Px(rect.height);
        }),
    );
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    tree.node_mut(node).unwrap().set_bounds(rect).unwrap();
    node
}

fn press(
    tree: &mut UiTree,
    root: NodeId,
    key: KeyCode,
    modifiers: Modifiers,
    repeat: bool,
) -> InputResponse {
    tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat,
        },
        Default::default(),
    )
}

fn scroller() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let content = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(300.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    assert!(tree.scroll_limit(root)[1] > 100.0);
    (tree, root, content)
}

#[test]
fn wheel_listener_and_both_explicit_scroll_stops_claim_passive_scroll() {
    for phased in [false, true] {
        for (filter, stop_scroll, listener) in [
            (PointerFilter::StopScroll, false, false),
            (PointerFilter::Stop, true, false),
            (PointerFilter::Stop, false, true),
        ] {
            let (mut tree, root, content) = scroller();
            tree.node_mut(content)
                .unwrap()
                .edit_style(|style| {
                    style.pointer_filter = filter;
                    style.stop_scroll = stop_scroll;
                })
                .unwrap();
            if listener {
                tree.set_event_actions(content, &[(EventKind::Wheel, ActionId(1))]);
            }
            let delta = [0.0, 35.0];
            let phase = if phased {
                PointerPhase::TrackpadScroll(delta, Modifiers::default(), ScrollPhase::Started)
            } else {
                PointerPhase::Wheel(delta, Modifiers::default())
            };
            assert!(mouse(&mut tree, root, phase, [25.0, 25.0]).consumed);
            assert_eq!(tree.scroll_offset(root), [0.0; 2]);
            assert_eq!(tree.drain_actions().count(), usize::from(listener));
        }
    }
}

#[test]
fn safe_corridor_pads_the_near_edge_and_expires_after_stationary_jitter() {
    let apex = [20.0, 20.0];
    let bounds = Rect::new(60.0, 10.0, 40.0, 20.0);
    let mut corridor = SafeCorridor::new(apex);
    let side = Some(PlacementSide::Right);
    assert!(!corridor.advance(bounds, side, apex, [59.0, 0.0]));
    corridor.tick(0.29);
    assert!(corridor.advance(bounds, side, apex, [59.0, 4.0]));
    corridor.tick(0.29);
    assert!(corridor.advance(bounds, side, [59.0, 4.0], [58.5, 4.2]));
    assert!(!corridor.advance(bounds, side, [59.0, 4.0], [50.0, 12.0]));
    corridor.tick(0.02);
    assert!(!corridor.is_active());
}

#[test]
fn safe_corridor_bridges_touching_and_slightly_overlapping_submenus() {
    let bounds = Rect::new(60.0, 10.0, 40.0, 20.0);
    for (side, edge, direction) in [
        (PlacementSide::Right, bounds.x, 1.0),
        (PlacementSide::Left, bounds.x + bounds.width, -1.0),
    ] {
        for overlap in [0.0, 2.0] {
            let apex = [edge + overlap * direction, 15.0];
            let mut corridor = SafeCorridor::new(apex);
            assert!(corridor.advance(bounds, Some(side), apex, [apex[0], 18.0]));
            let toward = [apex[0] + 2.0 * direction, 21.0];
            assert!(corridor.advance(bounds, Some(side), apex, toward));
            let away = [apex[0] - 2.0 * direction, 21.0];
            assert!(!corridor.advance(bounds, Some(side), toward, away));
        }
        let deep_overlap = [edge + 12.0 * direction, 15.0];
        assert!(!SafeCorridor::new(deep_overlap).advance(
            bounds,
            Some(side),
            deep_overlap,
            [deep_overlap[0] + direction, 16.0],
        ));
    }
}

#[test]
fn anchored_interactive_layers_retain_then_release_anchor_hover_in_the_gap() {
    for kind in [
        LayerKind::Popover,
        LayerKind::HoverCard,
        LayerKind::Tooltip,
        LayerKind::Menu,
    ] {
        let mut tree = UiTree::new();
        let root = box_at(
            &mut tree,
            None,
            Rect::new(0.0, 0.0, 200.0, 120.0),
            FocusMode::None,
        );
        let anchor = box_at(
            &mut tree,
            Some(root),
            Rect::new(0.0, 0.0, 30.0, 20.0),
            FocusMode::All,
        );
        let popup = box_at(
            &mut tree,
            None,
            Rect::new(0.0, 0.0, 60.0, 30.0),
            FocusMode::All,
        );
        let pass = LayoutPass::new(ViewportMetrics::new([200.0, 120.0]));
        tree.layout(pass);
        let anchor_rect = tree.visual_bounds(anchor).unwrap();
        let aim = [
            anchor_rect.x + anchor_rect.width - 1.0,
            anchor_rect.y + 10.0,
        ];
        assert_eq!(
            mouse(&mut tree, root, PointerPhase::Move([10.0, 0.0]), aim).target,
            Some(anchor)
        );
        tree.open_layer(
            root,
            Layer::new(popup, kind).with(|layer| {
                layer.anchor = Some(anchor);
                layer.occlude = true;
                layer.safe_corridor = true;
                layer.placement = Some(Placement {
                    side: PlacementSide::Right,
                    gap: 30.0,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 120.0])));
        let placed = tree.visual_bounds(popup).unwrap();
        let gap = [aim[0].midpoint(placed.x), aim[1]];
        assert_ne!(tree.hit_test(root, gap), Some(anchor));
        assert_eq!(
            mouse(
                &mut tree,
                root,
                PointerPhase::Move([gap[0] - aim[0], 0.0]),
                gap
            )
            .target,
            Some(anchor),
            "{kind:?}: {anchor_rect:?} -> {placed:?}, pointer {aim:?} -> {gap:?}"
        );
        assert!(
            tree.pseudo_state(anchor).contains(PseudoState::HOVERED),
            "{kind:?}"
        );
        let _ = tree.tick_animations(0.29);
        assert!(tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
        let _ = tree.tick_animations(0.02);
        assert!(!tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
        let inside = [placed.x + 4.0, placed.y + 10.0];
        assert_eq!(
            mouse(&mut tree, root, PointerPhase::Move([15.0, 0.0]), inside).target,
            Some(popup)
        );
    }
}

#[test]
fn closing_a_filtered_corridor_clears_its_cached_anchor_hit() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 200.0, 120.0),
        FocusMode::None,
    );
    let anchor = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 30.0, 20.0),
        FocusMode::All,
    );
    let popup = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 60.0, 30.0),
        FocusMode::All,
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 120.0])));
    let pointer = PointerId::Mouse;
    let filter = |node, _| node != root;
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    let point = [29.0, 10.0];
    let moved = PointerPhase::Move([0.0; 2]);
    assert_eq!(
        tree.dispatch(root, moved.at(pointer, point), options)
            .target,
        Some(anchor)
    );
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(anchor);
            layer.safe_corridor = true;
            layer.placement = Some(Placement {
                side: PlacementSide::Right,
                gap: 30.0,
                ..Default::default()
            });
        }),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 120.0])));
    let gap = [45.0, 10.0];
    assert_eq!(
        tree.dispatch(root, moved.at(pointer, gap), options).target,
        Some(anchor)
    );
    assert!(tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
    assert!(tree.close_layer(popup));
    assert!(!tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
    assert_eq!(tree.hit_test(root, gap), Some(root));
    tree.reconcile_pointer_hover_with_hit_filter(root, Some(&filter));
    assert!(!tree.pseudo_state(root).contains(PseudoState::HOVERED));
    tree.reconcile_pointer_hover_with_hit_filter(root, Some(&|_, _| true));
    assert!(tree.pseudo_state(root).contains(PseudoState::HOVERED));
}

#[test]
fn safe_corridor_belongs_to_the_opening_seat_and_clears_on_device_rebind() {
    use fret_core::{InputDeviceId, PointerDispatchOptions};

    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 200.0, 120.0),
        FocusMode::None,
    );
    let anchor = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 30.0, 20.0),
        FocusMode::All,
    );
    let popup = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 60.0, 30.0),
        FocusMode::All,
    );
    let layout = || LayoutPass::new(ViewportMetrics::new([200.0, 120.0]));
    tree.layout(layout());
    let owners = [InputDeviceId(1), InputDeviceId(2)];
    let secondary = SeatId(2);
    tree.set_pointer_device_seat(owners[1], secondary);
    let aim = [29.0, 10.0];
    let move_to = |tree: &mut UiTree, device, point| {
        tree.dispatch_with_pointer_options(
            root,
            PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        )
        .target
    };
    for device in owners {
        assert_eq!(move_to(&mut tree, device, aim), Some(anchor));
    }
    tree.open_layer_for_seat(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.occlude = true;
            layer.safe_corridor = true;
            layer.placement = Some(Placement {
                side: PlacementSide::Right,
                gap: 30.0,
                ..Default::default()
            });
        }),
        SeatId::PRIMARY,
    )
    .unwrap();
    tree.layout(layout());
    let opening = tree.opening_id(popup).unwrap();
    let gap = [
        aim[0].midpoint(tree.visual_bounds(popup).unwrap().x),
        aim[1],
    ];
    assert_ne!(move_to(&mut tree, owners[1], gap), Some(anchor));
    tree.resume_floating_hover(opening, (owners[1], PointerId::Mouse));
    assert!(!tree.floating_hover_held(opening, (owners[1], PointerId::Mouse)));
    assert_eq!(move_to(&mut tree, owners[0], gap), Some(anchor));
    assert!(tree.floating_hover_held(opening, (owners[0], PointerId::Mouse)));
    tree.set_pointer_device_seat(owners[0], secondary);
    assert!(!tree.floating_hover_held(opening, (owners[0], PointerId::Mouse)));
    assert_ne!(move_to(&mut tree, owners[0], gap), Some(anchor));
}

#[test]
fn middle_menu_corridor_keeps_all_scroll_off_the_filtered_underlay() {
    let mut tree = UiTree::new();
    let surface = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 400.0, 140.0),
        FocusMode::None,
    );
    let underlay = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(400.0);
            style.height = Length::Px(140.0);
            style.overflow_y = Overflow::Scroll;
        }),
    );
    tree.append_child(surface, underlay).unwrap();
    let content = box_at(
        &mut tree,
        Some(underlay),
        Rect::new(0.0, 0.0, 400.0, 360.0),
        FocusMode::All,
    );
    tree.set_event_actions(
        content,
        &[
            (EventKind::Click, ActionId(1)),
            (EventKind::Wheel, ActionId(2)),
        ],
    );
    let mut parent = None;
    let mut anchor = None;
    let mut middle_trigger = None;
    let mut panels = Vec::new();
    for _ in 0..3 {
        let panel = box_at(
            &mut tree,
            None,
            Rect::new(0.0, 0.0, 60.0, 40.0),
            FocusMode::None,
        );
        let trigger = box_at(
            &mut tree,
            Some(panel),
            Rect::new(0.0, 0.0, 60.0, 25.0),
            FocusMode::All,
        );
        tree.open_layer(
            surface,
            Layer::new(panel, LayerKind::Menu).with(|layer| {
                layer.anchor = anchor;
                layer.parent_layer = parent;
                layer.dismiss_on_wheel = true;
                layer.placement = anchor.map(|_| Placement {
                    side: PlacementSide::Right,
                    gap: 24.0,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
        middle_trigger = middle_trigger.or(Some(trigger));
        panels.push(panel);
        parent = Some(panel);
        anchor = Some(trigger);
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 140.0])));
    let trigger = middle_trigger.unwrap();
    let anchor_bounds = tree.visual_bounds(trigger).unwrap();
    let panel_bounds = tree.visual_bounds(panels[1]).unwrap();
    let aim = [
        anchor_bounds.x + anchor_bounds.width - 1.0,
        anchor_bounds.y + 12.0,
    ];
    let gap = [aim[0].midpoint(panel_bounds.x), aim[1]];
    assert_eq!(tree.hit_test(surface, gap), None);
    let filter = |node, _| node != content;
    let blocked = |node, _| node != content && node != underlay;
    let moved = PointerPhase::Move([0.0; 2]);
    for (phase, point, filter, target) in [
        (
            moved,
            aim,
            &filter as &fret_core::input::HitFilter<'_>,
            Some(trigger),
        ),
        (moved, gap, &filter, Some(trigger)),
        (
            PointerPhase::Wheel([0.0, 24.0], Modifiers::default()),
            gap,
            &blocked,
            None,
        ),
        (
            PointerPhase::Wheel([0.0, 24.0], Modifiers::default()),
            gap,
            &filter,
            None,
        ),
        (
            PointerPhase::TrackpadScroll([0.0, 16.0], Modifiers::default(), ScrollPhase::Started),
            gap,
            &filter,
            None,
        ),
    ] {
        let response = tree.dispatch(
            surface,
            phase.at(PointerId::Mouse, point),
            DispatchOptions {
                hit_filter: Some(filter),
                ..Default::default()
            },
        );
        assert_eq!(response.target, target);
        assert!(response.consumed);
        assert_eq!(tree.scroll_offset(underlay), [0.0; 2]);
        assert!(tree.pointer_hovers(PointerId::Mouse, trigger));
        assert!(panels.iter().all(|&panel| tree.layers().contains(panel)));
    }
    let inside = [panel_bounds.x + 4.0, gap[1]];
    assert_eq!(
        mouse(&mut tree, surface, moved, inside).target,
        Some(tree.children(panels[1])[0])
    );
    assert!(mouse(&mut tree, surface, moved, gap).consumed);
    assert_eq!(tree.pointer_hit_in(surface, PointerId::Mouse), None);
    assert!(!tree.pointer_hovers(PointerId::Mouse, tree.children(panels[1])[0]));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        assert!(mouse(&mut tree, surface, phase, gap).consumed);
    }
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn rested_menu_corridor_delivers_filtered_blank_hit_once() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 200.0, 120.0),
        FocusMode::None,
    );
    let trigger = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 30.0, 20.0),
        FocusMode::All,
    );
    let panel = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 60.0, 30.0),
        FocusMode::All,
    );
    let metrics = ViewportMetrics::new([200.0, 120.0]);
    tree.layout(LayoutPass::new(metrics));
    let filter = |node, _| node == trigger;
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    let moved = PointerPhase::Move([0.0; 2]);
    let pointer = PointerId::Mouse;
    let _ = tree.dispatch(root, moved.at(pointer, [29.0, 10.0]), options);
    tree.open_layer(
        root,
        Layer::new(panel, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(trigger);
            layer.safe_corridor = true;
            layer.placement = Some(Placement {
                side: PlacementSide::Right,
                gap: 28.0,
                ..Default::default()
            });
        }),
    )
    .unwrap();
    tree.layout(LayoutPass::new(metrics));
    let point = [45.0, 10.0];
    assert_eq!(
        tree.dispatch(root, moved.at(pointer, point), options)
            .target,
        Some(trigger)
    );
    let corridor_wake = |tree: &UiTree| {
        tree.surface_wake_snapshot(root, tree.frame_monotonic_ns())
            .unwrap()
            .sources
            .into_iter()
            .find(|source| source.reason == fret_core::WakeReason::SafeCorridor)
            .map(|source| source.demand)
    };
    assert_eq!(
        corridor_wake(&tree),
        Some(fret_core::WakeDemand::OneShotDeadline {
            deadline_ns: 300_000_000,
        })
    );
    let _ = tree.tick_animations(0.31);
    assert_eq!(corridor_wake(&tree), None);
    assert_eq!(tree.pointer_hit_in(root, pointer), None);
    assert_eq!(
        tree.take_rested_submenu_hover_update(),
        Some((root, None, ChangeSource::Mouse))
    );
    assert_eq!(tree.take_rested_submenu_hover_update(), None);
}

#[test]
fn corridor_connects_flush_vertical_edges_and_tolerates_curved_motion_until_stall() {
    let anchor = Rect::new(0.0, 20.0, 20.0, 20.0);
    for (side, popup, gap) in [
        (
            PlacementSide::Above,
            Rect::new(30.0, 0.0, 30.0, 20.0),
            [25.0, 20.0],
        ),
        (
            PlacementSide::Below,
            Rect::new(30.0, 40.0, 30.0, 20.0),
            [25.0, 40.0],
        ),
    ] {
        assert!(SafeCorridor::rect_poly_contains(anchor, popup, side, gap));
        assert!(!SafeCorridor::rect_poly_contains(
            anchor,
            popup,
            side,
            [70.0, gap[1]]
        ));
    }
    let mut corridor = SafeCorridor::with_stall([20.0, 20.0], Duration::from_millis(50));
    let popup = Rect::new(80.0, 0.0, 40.0, 60.0);
    for (from, to) in [
        ([20.0, 20.0], [38.0, 26.0]),
        ([38.0, 26.0], [36.0, 27.0]),
        ([36.0, 27.0], [55.0, 33.0]),
    ] {
        assert!(corridor.advance(popup, Some(PlacementSide::Right), from, to));
    }
    corridor.tick(0.03);
    assert!(corridor.advance(
        popup,
        Some(PlacementSide::Right),
        [55.0, 33.0],
        [54.0, 31.0]
    ));
    corridor.tick(0.021);
    assert!(!corridor.is_active());
}

#[test]
fn drag_and_explicit_capture_scroll_ancestors_only_on_caller_ticks() {
    for drag in [false, true] {
        let (mut tree, root, content) = scroller();
        if drag {
            tree.set_drag_source(content, Some(DragPayload::new(DragKindId(42), 1)));
        }
        let button = PointerButton::Primary;
        let pointer = PointerId::Mouse;
        let _ = mouse(&mut tree, root, PointerPhase::Down(button), [30.0, 50.0]);
        if !drag {
            assert!(tree.capture_pointer(fret_core::input::PointerCapture {
                id: pointer,
                button,
                target: content,
                pointer_lock: false,
                cancel_on_escape: true,
            }));
        }
        let _ = mouse(
            &mut tree,
            root,
            PointerPhase::Move([0.0, 46.0]),
            [30.0, 96.0],
        );
        assert_eq!(tree.drag_session().is_some(), drag);
        assert!(tree.has_active_animations());
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        let _ = tree.tick_animations(0.0);
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        assert!(tree.tick_animations(0.05));
        let first = tree.scroll_offset(root)[1];
        assert!(first > 0.0);
        assert!(tree.tick_animations(0.05));
        let second = tree.scroll_offset(root)[1];
        assert!((second - first * 2.0).abs() < 0.001);
        assert!(mouse(&mut tree, root, PointerPhase::Up(button), [30.0, 96.0]).consumed);
        let _ = tree.tick_animations(0.1);
        assert_eq!(tree.scroll_offset(root)[1], second);
    }
}

#[test]
fn captured_edge_scroll_stops_on_leave_and_outside_the_edge_band() {
    let (mut tree, scroller, content) = scroller();
    let surface = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 100.0, 200.0),
        FocusMode::None,
    );
    tree.append_child(surface, scroller).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 200.0])));
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let _ = mouse(&mut tree, surface, PointerPhase::Down(button), [30.0, 50.0]);
    assert!(tree.capture_pointer(fret_core::input::PointerCapture {
        id: pointer,
        button,
        target: content,
        pointer_lock: false,
        cancel_on_escape: true,
    }));
    let moved = PointerPhase::Move([0.0; 2]);
    let _ = mouse(&mut tree, surface, moved, [30.0, 96.0]);
    assert!(tree.tick_animations(0.05));
    let offset = tree.scroll_offset(scroller);
    assert!(offset[1] > 0.0);
    let _ = tree.dispatch(
        surface,
        InputEvent::PointerLeave { id: pointer },
        Default::default(),
    );
    assert_eq!(tree.pointer_capture(pointer).unwrap().target, content);
    for far_y in [None, Some(130.0), Some(-30.0)] {
        if let Some(y) = far_y {
            let _ = mouse(&mut tree, surface, moved, [30.0, y]);
        }
        assert!(!tree.has_active_animations());
        let _ = tree.tick_animations(0.05);
        assert_eq!(tree.scroll_offset(scroller), offset);
    }
    let _ = mouse(&mut tree, surface, moved, [30.0, 110.0]);
    assert!(tree.tick_animations(0.05));
    assert!(tree.scroll_offset(scroller)[1] > offset[1]);
    assert!(mouse(&mut tree, surface, PointerPhase::Up(button), [30.0, 110.0]).consumed);
    assert!(tree.pointer_capture(pointer).is_none());
}

#[test]
fn capture_transfer_preserves_lock_and_routes_one_release_to_the_destination() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 90.0, 60.0),
        FocusMode::None,
    );
    let source = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 30.0, 30.0),
        FocusMode::None,
    );
    let popup = box_at(
        &mut tree,
        None,
        Rect::new(35.0, 0.0, 30.0, 30.0),
        FocusMode::None,
    );
    let disabled = box_at(
        &mut tree,
        Some(popup),
        Rect::new(35.0, 0.0, 15.0, 15.0),
        FocusMode::None,
    );
    let foreign = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, Layer::new(popup, LayerKind::Popover))
        .unwrap();
    tree.set_event_actions(
        source,
        &[
            (EventKind::PointerUp, ActionId(1)),
            (EventKind::Click, ActionId(2)),
        ],
    );
    tree.set_event_actions(
        popup,
        &[
            (EventKind::PointerUp, ActionId(3)),
            (EventKind::Click, ActionId(4)),
        ],
    );
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let _ = mouse(&mut tree, root, PointerPhase::Down(button), [5.0, 5.0]);
    assert!(tree.capture_pointer(fret_core::input::PointerCapture {
        id,
        button,
        target: source,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    assert!(tree.pseudo_state(source).contains(PseudoState::HOVERED));
    assert!(!tree.pseudo_state(popup).contains(PseudoState::HOVERED));
    assert!(!tree.transfer_pointer_capture(id, foreign));
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    assert!(!tree.transfer_pointer_capture(id, disabled));
    assert!(tree.transfer_pointer_capture(id, popup));
    assert!(!tree.pseudo_state(source).contains(PseudoState::HOVERED));
    assert!(tree.pseudo_state(popup).contains(PseudoState::HOVERED));
    let capture = tree.pointer_capture(id).unwrap();
    assert_eq!(capture.target, popup);
    assert_eq!(capture.button, button);
    assert!(capture.pointer_lock && capture.cancel_on_escape);
    assert!(tree.take_pointer_lock_request().is_none());
    assert!(tree.pending_actions().is_empty());
    let release = mouse(&mut tree, root, PointerPhase::Up(button), [85.0, 55.0]);
    assert!(release.consumed);
    assert_eq!(release.target, Some(popup));
    assert_eq!(release.pointer_lock, Some(false));
    assert!(tree.pointer_capture(id).is_none());
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(3),
            ..
        }]
    ));
}

#[test]
fn trackpad_gestures_bubble_without_capturing_or_emitting_clicks() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 120.0, 80.0),
        FocusMode::None,
    );
    let child = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 40.0, 40.0),
        FocusMode::All,
    );
    tree.set_event_actions(
        root,
        &[
            (EventKind::Pinch, ActionId(1)),
            (EventKind::Rotate, ActionId(2)),
            (EventKind::DoubleTap, ActionId(3)),
        ],
    );
    tree.set_event_actions(
        child,
        &[
            (EventKind::Click, ActionId(4)),
            (EventKind::DoubleClick, ActionId(5)),
        ],
    );
    let pointer = PointerId::Mouse;
    let position = [5.0, 5.0];
    let events = [
        InputEvent::Pinch {
            pointer,
            position,
            delta: 0.3,
            phase: ScrollPhase::Started,
        },
        InputEvent::Rotate {
            pointer,
            position,
            delta: -15.0,
            phase: ScrollPhase::Moved,
        },
        InputEvent::DoubleTap { pointer, position },
    ];
    for (event, action) in events.iter().zip([ActionId(1), ActionId(2), ActionId(3)]) {
        let response = tree.dispatch(root, event.clone(), Default::default());
        assert!(response.consumed);
        assert_eq!(response.target, Some(child));
        assert!(
            matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { source, action: received, .. }] if *source == root && *received == action)
        );
        assert!(tree.pointer_capture(pointer).is_none());
        assert!(tree.focused().is_none());
    }
    tree.set_pseudo_state(child, PseudoState::DISABLED, true);
    let _ = tree.dispatch(root, events[0].clone(), Default::default());
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn gamepad_axes_coalesce_into_eight_directions_and_keep_explicit_links_first() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 200.0, 200.0),
        FocusMode::None,
    );
    let origin = Rect::new(90.0, 90.0, 16.0, 16.0);
    let center = box_at(&mut tree, Some(root), origin, FocusMode::All);
    let seat = SeatId(9);
    let directions = [
        (NavDirection::Up, [0.0, -1.0]),
        (NavDirection::Down, [0.0, 1.0]),
        (NavDirection::Left, [-1.0, 0.0]),
        (NavDirection::Right, [1.0, 0.0]),
        (NavDirection::UpLeft, [-1.0, -1.0]),
        (NavDirection::UpRight, [1.0, -1.0]),
        (NavDirection::DownLeft, [-1.0, 1.0]),
        (NavDirection::DownRight, [1.0, 1.0]),
    ];
    let targets = directions.map(|(direction, stick)| {
        let rect = origin.translated(stick.map(|axis| axis * 45.0));
        assert!(matches!(
            SpatialNav::score(origin, rect, direction),
            Some((false, _))
        ));
        box_at(&mut tree, Some(root), rect, FocusMode::All)
    });
    let axis = |tree: &mut UiTree, axis, value| {
        let _ = tree.dispatch(
            root,
            InputEvent::GamepadAxis { seat, axis, value },
            Default::default(),
        );
    };
    let stick = |tree: &mut UiTree, [horizontal, vertical]: [f32; 2]| {
        axis(tree, GamepadAxis::LeftStickX, horizontal);
        axis(tree, GamepadAxis::LeftStickY, vertical);
        let _ = tree.tick_animations(0.0);
    };
    for ((_, vector), target) in directions.into_iter().zip(targets) {
        assert!(tree.set_focus_for_seat(root, seat, center));
        stick(&mut tree, [0.0; 2]);
        let _ = tree.tick_animations(0.1);
        stick(&mut tree, vector);
        assert_eq!(tree.focused_for_seat(seat), Some(target));
        assert!(tree.set_focus_for_seat(root, seat, center));
        stick(&mut tree, vector);
        assert_eq!(tree.focused_for_seat(seat), Some(center));
    }
    assert_eq!(tree.focused(), None);
    assert_eq!(
        tree.active_input_device_for_seat(seat),
        ActiveInputDevice::Gamepad
    );
    stick(&mut tree, [0.0; 2]);
    tree.set_nav_neighbors(
        center,
        Some(NavNeighbors {
            up_right: NavTarget::Node(targets[2]),
            down_right: NavTarget::Block,
            ..Default::default()
        }),
    );
    stick(&mut tree, [0.7, -0.7]);
    assert_eq!(tree.focused_for_seat(seat), Some(targets[2]));
    assert!(tree.set_focus_for_seat(root, seat, center));
    stick(&mut tree, [1.0, 1.0]);
    assert_eq!(tree.focused_for_seat(seat), Some(center));
    for (kind, value, expected) in [
        (GamepadAxis::RightStickX, 5.0, 1.0),
        (GamepadAxis::RightStickY, -5.0, -1.0),
        (GamepadAxis::L2, -0.1, 0.0),
        (GamepadAxis::R2, 0.7, 0.7),
        (GamepadAxis::RightStickX, f32::NAN, 0.0),
        (GamepadAxis::LeftStickY, f32::INFINITY, 0.0),
    ] {
        axis(&mut tree, kind, value);
        assert_eq!(tree.gamepad_axis(seat, kind), expected);
    }
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    let _ = tree.tick_animations(0.0);
    assert_eq!(tree.gamepad_axis(seat, GamepadAxis::R2), 0.0);
    assert_eq!(tree.focused_for_seat(seat), Some(center));
}

#[test]
fn engine_only_axes_cannot_queue_or_retain_navigation_for_the_blocked_seat() {
    let mut tree = UiTree::new();
    let surface = |tree: &mut UiTree| {
        let root = box_at(
            tree,
            None,
            Rect::new(0.0, 0.0, 160.0, 80.0),
            FocusMode::None,
        );
        let items = [10.0, 60.0, 110.0].map(|x| {
            box_at(
                tree,
                Some(root),
                Rect::new(x, 10.0, 20.0, 20.0),
                FocusMode::All,
            )
        });
        (root, items)
    };
    let (root, [current, blocked, next]) = surface(&mut tree);
    let (other_root, [other_current, other_next, _]) = surface(&mut tree);
    let (seat, other_seat) = (SeatId(3), SeatId(9));
    let sample = |tree: &mut UiTree, root, seat, value| {
        tree.dispatch(
            root,
            InputEvent::GamepadAxis {
                seat,
                axis: GamepadAxis::LeftStickX,
                value,
            },
            Default::default(),
        )
    };
    assert!(tree.set_focus_for_seat(root, seat, current));
    assert!(tree.set_focus_for_seat(other_root, other_seat, other_current));
    tree.set_active_stack_scope(current, Some(InputRoutePolicy::EngineOnly));
    let response = sample(&mut tree, root, seat, 1.0);
    assert_eq!(response.verdict, RoutingVerdict::PassToEngine);
    assert_eq!(tree.gamepad_axis(seat, GamepadAxis::LeftStickX), 0.0);
    let _ = tree.tick_animations(0.0);
    assert_eq!(tree.focused_for_seat(seat), Some(current));

    tree.set_active_stack_scope(current, Some(InputRoutePolicy::UiOnly));
    let response = sample(&mut tree, root, seat, 1.0);
    assert_eq!(response.verdict, RoutingVerdict::ConsumedByUi);
    let _ = sample(&mut tree, other_root, other_seat, 1.0);
    tree.set_active_stack_scope(current, Some(InputRoutePolicy::EngineOnly));
    assert_eq!(tree.gamepad_axis(seat, GamepadAxis::LeftStickX), 0.0);
    let _ = tree.tick_animations(0.0);
    assert_eq!(tree.focused_for_seat(seat), Some(current));
    assert_eq!(tree.focused_for_seat(other_seat), Some(other_next));

    tree.set_active_stack_scope(current, None);
    tree.set_active_stack_scope(blocked, Some(InputRoutePolicy::EngineOnly));
    tree.set_nav_neighbors(
        current,
        Some(NavNeighbors {
            right: NavTarget::Node(blocked),
            ..Default::default()
        }),
    );
    let _ = sample(&mut tree, root, seat, 1.0);
    let _ = tree.tick_animations(0.0);
    assert_eq!(tree.focused_for_seat(seat), Some(next));
}

#[test]
fn focus_modes_select_the_correct_input_routes() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 180.0, 60.0),
        FocusMode::None,
    );
    let modes = [
        FocusMode::None,
        FocusMode::Click,
        FocusMode::Accessibility,
        FocusMode::All,
    ];
    let mut nodes = Vec::new();
    for (index, mode) in modes.into_iter().enumerate() {
        let left = index as f32 * 30.0;
        let node = box_at(
            &mut tree,
            Some(root),
            Rect::new(left, 0.0, 25.0, 25.0),
            mode,
        );
        nodes.push(node);
        assert_eq!(tree.focus_mode(node), mode);
        assert_eq!(tree.set_focus_in(root, node), mode != FocusMode::None);
        tree.set_focus(None);
        let point = [left + 5.0, 5.0];
        let _ = mouse(
            &mut tree,
            root,
            PointerPhase::Down(PointerButton::Primary),
            point,
        );
        assert_eq!(
            tree.focused(),
            matches!(mode, FocusMode::Click | FocusMode::All).then_some(node)
        );
        let _ = mouse(
            &mut tree,
            root,
            PointerPhase::Up(PointerButton::Primary),
            point,
        );
        assert_eq!(
            tree.set_accessibility_focus(root, node),
            matches!(mode, FocusMode::Accessibility | FocusMode::All)
        );
    }
    tree.set_focus(None);
    assert!(press(&mut tree, root, KeyCode::Tab, Modifiers::default(), false).consumed);
    assert_eq!(tree.focused(), Some(nodes[3]));
    assert!(
        !press(
            &mut tree,
            root,
            KeyCode::Arrow(NavDirection::Left),
            Modifiers::default(),
            false
        )
        .consumed
    );
    assert_eq!(tree.focused(), Some(nodes[3]));
}

#[test]
fn a_pointer_trap_hits_through_overlapping_siblings_and_restores_on_scope_exit() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 140.0, 120.0),
        FocusMode::None,
    );
    let scope = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 70.0, 60.0),
        FocusMode::None,
    );
    let inside = box_at(
        &mut tree,
        Some(scope),
        Rect::new(0.0, 0.0, 30.0, 30.0),
        FocusMode::All,
    );
    let outside = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 120.0, 100.0),
        FocusMode::Click,
    );
    assert_eq!(tree.hit_test(root, [15.0, 15.0]), Some(outside));
    for remove in [false, true] {
        tree.set_focus_scope(
            scope,
            Some(FocusScope {
                return_focus: Some(outside),
                trap_pointer: true,
                ..Default::default()
            }),
        );
        assert!(tree.set_focus_in(root, inside));
        assert_eq!(tree.hit_test(root, [15.0, 15.0]), Some(inside));
        assert_eq!(tree.hit_test(root, [95.0, 90.0]), None);
        let down = mouse(
            &mut tree,
            root,
            PointerPhase::Down(PointerButton::Primary),
            [95.0, 90.0],
        );
        assert!(down.consumed && down.target.is_none());
        let _ = mouse(
            &mut tree,
            root,
            PointerPhase::Up(PointerButton::Primary),
            [95.0, 90.0],
        );
        if remove {
            assert!(tree.remove_subtree(scope));
        } else {
            tree.set_focus_scope(scope, None);
        }
        assert_eq!(tree.focused(), Some(outside));
        assert_eq!(tree.hit_test(root, [15.0, 15.0]), Some(outside));
    }
}

#[test]
fn hostless_clipboard_validates_ime_readonly_secrets_and_the_request_editor() {
    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(platform);
        let root = tree.spawn(
            NodeKind::Text("copy me".into()),
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.set_text_input(root, Some(Default::default()));
        assert!(tree.set_focus_in(root, root));
        let key = |tree: &mut UiTree, letter: &str, repeat| {
            press(
                tree,
                root,
                KeyCode::Character(letter.into()),
                Modifiers {
                    caps_lock: true,
                    num_lock: true,
                    ..platform.primary_modifiers()
                },
                repeat,
            )
        };
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        let copy = key(&mut tree, "C", false).clipboard.unwrap();
        assert_eq!(copy.intent(), ClipboardIntent::Copy);
        assert_eq!(tree.clipboard_text(copy), Some("copy"));
        let repeat = key(&mut tree, "C", true);
        assert!(repeat.consumed && repeat.clipboard.is_none());
        let cut = key(&mut tree, "X", false).clipboard.unwrap();
        assert_eq!(cut.intent(), ClipboardIntent::Cut);
        assert_eq!(tree.clipboard_text(cut), Some("copy"));
        assert_eq!(tree.text_edit(root).unwrap().draft(), "copy me");
        assert!(tree.confirm_clipboard_cut(cut));
        assert_eq!(tree.text_edit(root).unwrap().draft(), " me");
        let paste = key(&mut tree, "V", false).clipboard.unwrap();
        assert_eq!(paste.intent(), ClipboardIntent::Paste);
        assert!(tree.apply_clipboard_paste(paste, "edit"));
        assert_eq!(tree.text_edit(root).unwrap().draft(), "edit me");
        let paste = key(&mut tree, "V", false).clipboard.unwrap();
        let mut foreign = UiTree::new();
        assert!(!foreign.apply_clipboard_paste(paste, "ignored"));
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        assert!(!tree.apply_clipboard_paste(paste, "ignored"));
        let paste = key(&mut tree, "V", false).clipboard.unwrap();
        let _ = tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "あ".into(),
                selection_utf16: None,
            },
            Default::default(),
        );
        assert!(key(&mut tree, "V", false).clipboard.is_none());
        assert!(!tree.apply_clipboard_paste(paste, "ignored"));
        let _ = press(
            &mut tree,
            root,
            KeyCode::Escape,
            Modifiers::default(),
            false,
        );
        tree.set_pseudo_state(root, PseudoState::READ_ONLY, true);
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        assert_eq!(
            key(&mut tree, "C", false)
                .clipboard
                .and_then(|request| tree.clipboard_text(request)),
            Some("copy")
        );
        assert!(key(&mut tree, "X", false).clipboard.is_none());
        assert!(key(&mut tree, "V", false).clipboard.is_none());
        tree.set_pseudo_state(root, PseudoState::READ_ONLY, false);
        assert!(tree.is_text_editing(root));
        tree.node_mut(root)
            .unwrap()
            .set_semantics(Some(fret_core::semantics::SemanticsNode::default().with(
                |node| node.flags = fret_core::semantics::SemanticsFlags::SECRET,
            )))
            .unwrap();
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        assert!(key(&mut tree, "C", false).clipboard.is_none());
        assert!(key(&mut tree, "X", false).clipboard.is_none());
        tree.set_focus(None);
        assert!(!tree.apply_clipboard_paste(paste, "ignored"));
        assert!(!tree.pending_actions().iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                source_kind: ChangeSource::Keyboard,
                ..
            }
        )));
    }
}

#[test]
fn nav_continuation_coalesces_and_runs_once_after_layout() {
    use fret_core::layout::FlexDirection;

    let mut tree = UiTree::new();
    let rect = Rect::new(0.0, 0.0, 200.0, 60.0);
    let root = box_at(&mut tree, None, rect, FocusMode::None);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.flex_direction = FlexDirection::Row)
        .unwrap();
    let grid = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 50.0, 30.0),
        FocusMode::None,
    );
    let origin = box_at(
        &mut tree,
        Some(grid),
        Rect::new(0.0, 0.0, 20.0, 20.0),
        FocusMode::All,
    );
    let first = box_at(
        &mut tree,
        Some(root),
        Rect::new(50.0, 0.0, 20.0, 20.0),
        FocusMode::All,
    );
    let last = box_at(
        &mut tree,
        Some(root),
        Rect::new(70.0, 0.0, 20.0, 20.0),
        FocusMode::All,
    );
    let seat = SeatId(7);
    let navigate = |tree: &mut UiTree, direction| {
        tree.dispatch(
            root,
            InputEvent::Navigate {
                direction,
                device: ActiveInputDevice::Gamepad,
                seat,
            },
            Default::default(),
        )
    };
    let metrics = ViewportMetrics::new([rect.width, rect.height]);

    assert!(tree.set_focus_for_seat(root, seat, origin));
    assert!(tree.continue_nav_at_boundary(root, seat, grid, NavDirection::Right));
    let pending = tree.nav_continuation(root, seat).unwrap();
    assert!(navigate(&mut tree, NavDirection::Right).consumed);
    assert_eq!(tree.nav_continuation(root, seat), Some(pending));
    assert_eq!(tree.focused_for_seat(seat), Some(origin));
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.nav_continuation(root, seat), None);
    assert_eq!(tree.focused_for_seat(seat), Some(first));
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.focused_for_seat(seat), Some(first));
    assert!(navigate(&mut tree, NavDirection::Right).consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(last));

    assert!(tree.set_focus_for_seat(root, seat, origin));
    assert!(tree.defer_nav_continuation(root, seat, grid, NavDirection::Right));
    let _ = navigate(&mut tree, NavDirection::Left);
    assert!(!tree.cancel_nav_continuation(root, seat));
    assert!(tree.defer_nav_continuation(root, seat, grid, NavDirection::Right));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.cancel_nav_continuation(root, seat));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
    assert!(tree.continue_nav_at_boundary(root, seat, grid, NavDirection::Right));
    assert_eq!(tree.focused_for_seat(seat), Some(first));

    let layer = box_at(&mut tree, None, rect, FocusMode::None);
    let item = box_at(&mut tree, Some(layer), rect, FocusMode::All);
    tree.open_layer(root, Layer::new(layer, LayerKind::Modal))
        .unwrap();
    assert!(tree.set_focus_for_seat(root, seat, item));
    assert!(tree.defer_nav_continuation(root, seat, layer, NavDirection::Right));
    assert!(tree.close_layer(layer));
    assert!(!tree.cancel_nav_continuation(root, seat));
}

#[test]
fn gamepad_settings_apply_per_seat_and_lock_out_opposite_snap_back() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 160.0, 60.0),
        FocusMode::None,
    );
    let [left, center, right] = [10.0, 60.0, 110.0].map(|x| {
        box_at(
            &mut tree,
            Some(root),
            Rect::new(x, 10.0, 20.0, 20.0),
            FocusMode::All,
        )
    });
    let (custom, default) = (SeatId(3), SeatId(4));
    let settings = fret_core::AxisSettings {
        deadzone: 0.55,
        livezone: 0.9,
        engage_threshold: 0.75,
        release_threshold: 0.2,
    };
    assert!(tree.set_gamepad_axis_settings(custom, settings));
    assert!(!tree.set_gamepad_axis_settings(
        custom,
        fret_core::AxisSettings {
            deadzone: f32::NAN,
            ..settings
        }
    ));
    assert_eq!(tree.gamepad_axis_settings(custom), settings);
    assert_eq!(
        tree.gamepad_axis_settings(default),
        fret_core::AxisSettings::default()
    );
    for seat in [custom, default] {
        assert!(tree.set_focus_for_seat(root, seat, center));
    }
    let stick = |tree: &mut UiTree, ms: u64, seat, value| {
        tree.sample_frame_time(ms * 1_000_000);
        let _ = tree.dispatch(
            root,
            InputEvent::GamepadAxis {
                seat,
                axis: GamepadAxis::LeftStickX,
                value,
            },
            Default::default(),
        );
        let _ = tree.tick_animations(0.0);
    };
    stick(&mut tree, 0, custom, 0.65);
    stick(&mut tree, 0, default, 0.65);
    assert_eq!(tree.focused_for_seat(custom), Some(center));
    assert_eq!(tree.focused_for_seat(default), Some(right));
    stick(&mut tree, 1, default, 0.0);
    stick(&mut tree, 5, custom, 1.0);
    assert_eq!(tree.focused_for_seat(custom), Some(right));
    assert!(tree.set_focus_for_seat(root, custom, center));
    stick(&mut tree, 6, custom, 0.65);
    assert!(
        tree.surface_wake_snapshot(root, 6_000_000)
            .unwrap()
            .sources
            .iter()
            .any(
                |source| source.reason == fret_core::WakeReason::GamepadRepeat
                    && source.demand
                        == fret_core::WakeDemand::OneShotDeadline {
                            deadline_ns: 355_000_000
                        }
            )
    );
    stick(&mut tree, 10, custom, 0.0);
    stick(&mut tree, 11, custom, -1.0);
    assert_eq!(tree.focused_for_seat(custom), Some(center));
    stick(&mut tree, 91, custom, -1.0);
    assert_eq!(tree.focused_for_seat(custom), Some(left));
}

#[test]
fn gamepad_hold_accelerates_and_only_repeats_while_held() {
    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 250.0, 60.0),
        FocusMode::None,
    );
    let items = [0.0, 30.0, 60.0, 90.0, 120.0, 150.0].map(|x| {
        box_at(
            &mut tree,
            Some(root),
            Rect::new(x, 10.0, 20.0, 20.0),
            FocusMode::All,
        )
    });
    let seat = SeatId(7);
    let direction = NavDirection::Right;
    assert!(tree.set_focus_for_seat(root, seat, items[0]));
    assert!(tree.set_gamepad_repeat_settings(
        seat,
        fret_core::GamepadRepeatSettings {
            initial_delay: Duration::from_millis(100),
            repeat_interval: Duration::from_millis(50),
            min_interval: Duration::from_millis(35)
        }
    ));
    let sample = |tree: &mut UiTree, ms: u64| {
        tree.sample_frame_time(ms * 1_000_000);
        let _ = tree.tick_animations(0.0);
    };
    let hold = |tree: &mut UiTree, direction| {
        let _ = tree.dispatch(
            root,
            InputEvent::GamepadNavigationHold { seat, direction },
            Default::default(),
        );
    };
    sample(&mut tree, 0);
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    );
    sample(&mut tree, 500);
    assert_eq!(tree.focused_for_seat(seat), Some(items[1]));
    hold(&mut tree, Some(direction));
    for (ms, item) in [(500, 2), (599, 2), (600, 3), (650, 4), (689, 4), (690, 5)] {
        sample(&mut tree, ms);
        assert_eq!(tree.focused_for_seat(seat), Some(items[item]));
    }
    let repeat_wake = |tree: &UiTree, now| {
        tree.surface_wake_snapshot(root, now)
            .unwrap()
            .sources
            .into_iter()
            .find(|source| source.reason == fret_core::WakeReason::GamepadRepeat)
            .map(|source| source.demand)
    };
    assert_eq!(
        repeat_wake(&tree, 690_000_000),
        Some(fret_core::WakeDemand::OneShotDeadline {
            deadline_ns: 725_000_000
        })
    );
    assert!(tree.set_focus_for_seat(root, seat, items[0]));
    hold(&mut tree, None);
    assert_eq!(repeat_wake(&tree, 690_000_000), None);
    sample(&mut tree, 900);
    assert_eq!(tree.focused_for_seat(seat), Some(items[0]));

    hold(&mut tree, Some(direction));
    sample(&mut tree, 901);
    tree.disconnect_gamepad_seat(seat);
    assert!(tree.set_focus_for_seat(root, seat, items[0]));
    assert_eq!(repeat_wake(&tree, 901_000_000), None);
    sample(&mut tree, 1200);
    assert_eq!(tree.focused_for_seat(seat), Some(items[0]));
}

#[test]
fn spatial_navigation_excludes_behind_horizon_nodes_and_restores_scope_memory() {
    use fret_core::Transform2d;

    let mut tree = UiTree::new();
    let root = box_at(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 200.0, 80.0),
        FocusMode::None,
    );
    let scope = box_at(
        &mut tree,
        Some(root),
        Rect::new(5.0, 0.0, 130.0, 60.0),
        FocusMode::None,
    );
    let hidden = box_at(
        &mut tree,
        Some(root),
        Rect::new(145.0, 10.0, 20.0, 20.0),
        FocusMode::All,
    );
    let from = box_at(
        &mut tree,
        Some(root),
        Rect::new(175.0, 10.0, 20.0, 20.0),
        FocusMode::All,
    );
    let near = box_at(
        &mut tree,
        Some(scope),
        Rect::new(100.0, 10.0, 20.0, 20.0),
        FocusMode::All,
    );
    let remembered = box_at(
        &mut tree,
        Some(scope),
        Rect::new(15.0, 10.0, 20.0, 20.0),
        FocusMode::All,
    );
    tree.node_mut(root)
        .unwrap()
        .set_transform(Transform2d {
            perspective: 100.0,
            ..Default::default()
        })
        .unwrap();
    tree.node_mut(hidden)
        .unwrap()
        .set_transform(Transform2d {
            translate_z: 101.0,
            ..Default::default()
        })
        .unwrap();
    tree.node_mut(near)
        .unwrap()
        .set_transform(Transform2d {
            rotate_y: 0.3,
            ..Default::default()
        })
        .unwrap();
    tree.set_focus_scope(
        scope,
        Some(FocusScope {
            remember_last: true,
            ..Default::default()
        }),
    );
    let seat = SeatId::PRIMARY;
    let left = |tree: &mut UiTree| {
        tree.dispatch(
            root,
            InputEvent::Navigate {
                direction: NavDirection::Left,
                device: ActiveInputDevice::Gamepad,
                seat,
            },
            Default::default(),
        )
    };
    assert_eq!(tree.visual_bounds(hidden), None);
    assert!(tree.set_focus_for_seat(root, seat, hidden));
    let _ = left(&mut tree);
    assert_eq!(tree.focused_for_seat(seat), Some(hidden));
    assert!(tree.set_focus_for_seat(root, seat, from));
    assert!(left(&mut tree).consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(near));
    assert!(tree.set_focus_for_seat(root, seat, remembered));
    assert!(tree.set_focus_for_seat(root, seat, from));
    assert!(left(&mut tree).consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(remembered));
}
