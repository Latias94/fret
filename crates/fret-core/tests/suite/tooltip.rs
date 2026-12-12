use super::common::mouse;

use fret_core::behaviors::{FocusCause, Layer, LayerKind, Tooltip};
use fret_core::input::PointerPhase;
use fret_core::layout::{LayoutPass, Length, Position, ViewportMetrics};
use fret_core::{
    ActionId, EventKind, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NodeId,
    NodeKind, NodeStyle, PointerButton, PointerFilter, PointerId, PseudoState, UiAction, UiTree,
};
use fret_render::Rect;

fn box_at(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect, focusable: bool) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::from(focusable);
            style.width = Length::Px(rect.width);
            style.height = Length::Px(rect.height);
            if parent.is_some() {
                style.position = Position::Absolute;
                style.inset.start = Length::Px(rect.x);
                style.inset.top = Length::Px(rect.y);
            }
        }),
    );
    if let Some(parent) = parent {
        tree.append_child(parent, id).unwrap();
    }
    tree.node_mut(id).unwrap().set_bounds(rect).unwrap();
    id
}

fn tooltip(tree: &mut UiTree, root: NodeId, x: f32) -> (NodeId, NodeId) {
    let anchor = box_at(tree, Some(root), Rect::new(x, 10.0, 28.0, 18.0), true);
    let content = box_at(tree, None, Rect::new(0.0, 0.0, 40.0, 16.0), false);
    tree.set_tooltip(anchor, Some(Tooltip::new(content)))
        .unwrap();
    (anchor, content)
}

fn hover(tree: &mut UiTree, root: NodeId, point: [f32; 2]) -> InputResponse {
    mouse(tree, root, PointerPhase::Move([8.0, 0.0]), point)
}

fn key(tree: &mut UiTree, root: NodeId, code: KeyCode, shift: bool) -> InputResponse {
    tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                code,
                Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            ),
            repeat: false,
        },
        Default::default(),
    )
}

#[test]
fn tooltip_uses_an_absolute_wake_deadline_without_continuous_frames() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (anchor, content) = tooltip(&mut tree, root, 24.0);
    let mut spec = Tooltip::new(content);
    spec.dwell_seconds = 0.5;
    tree.set_tooltip(anchor, Some(spec)).unwrap();
    tree.sample_frame_time(1_000_000_000);
    assert_eq!(hover(&mut tree, root, [30.0, 20.0]).target, Some(anchor));
    let wake_at = |tree: &UiTree, now| tree.surface_wake_demand(root, now).demand.deadline_ns();
    assert_eq!(wake_at(&tree, 1_000_000_000), Some(1_500_000_000));
    assert_eq!(wake_at(&tree, 1_250_000_000), Some(1_500_000_000));
    assert!(!tree.has_active_animations());

    tree.sample_frame_time(1_499_999_999);
    let _ = tree.tick_animations(0.1);
    assert!(!tree.layers().contains(content));
    tree.sample_frame_time(1_500_000_000);
    assert!(tree.tick_animations(0.0));
    assert!(tree.layers().contains(content));
    assert_eq!(wake_at(&tree, 1_500_000_000), None);
}

#[test]
fn escape_only_dismisses_the_presenting_seats_tooltip_in_a_shared_mount() {
    use fret_core::{InputDeviceId, PointerDispatchOptions, SeatId};
    use std::sync::Arc;

    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(root, Arc::downgrade(&lifetime), 4, 4)
        .unwrap();
    let (anchor, content) = tooltip(&mut tree, root, 24.0);
    let other = box_at(
        &mut tree,
        Some(root),
        Rect::new(60.0, 10.0, 30.0, 18.0),
        true,
    );
    let secondary = SeatId(2);
    let second_keyboard = InputDeviceId(2);
    tree.set_pointer_device_seat(second_keyboard, secondary);
    assert!(tree.set_focus_for_seat(root, secondary, other));
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, anchor));
    assert_eq!(hover(&mut tree, root, [30.0, 20.0]).target, Some(anchor));
    assert!(tree.tick_tooltips(root, 1.0));
    let opening = tree.opening_id(content).unwrap();
    assert_eq!(
        tree.presentation_seat(content),
        Some(tree.seat_stamp(SeatId::PRIMARY))
    );
    let response = tree.dispatch_with_pointer_options(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(second_keyboard),
            ..Default::default()
        },
    );
    assert!(!response.consumed);
    assert_eq!(tree.opening_id(content), Some(opening));
    assert!(key(&mut tree, root, KeyCode::Escape, false).consumed);
    assert_eq!(tree.opening_id(content), None);
}

#[test]
fn same_anchor_focus_adopts_the_open_tooltip_from_another_seat() {
    use fret_core::{InputDeviceId, PointerDispatchOptions, SeatId};
    use std::sync::Arc;

    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(root, Arc::downgrade(&lifetime), 1, 1)
        .unwrap();
    let (anchor, content) = tooltip(&mut tree, root, 24.0);
    let seat = SeatId(2);
    let keyboard = InputDeviceId(2);
    tree.set_pointer_device_seat(keyboard, seat);
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, anchor));
    assert_eq!(hover(&mut tree, root, [30.0, 20.0]).target, Some(anchor));
    assert!(tree.tick_tooltips(root, 1.0));
    let opening = tree.opening_id(content).unwrap();
    let dispatch = |tree: &mut UiTree, code| {
        tree.dispatch_with_pointer_options(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(code, Modifiers::default()),
                repeat: false,
            },
            Default::default(),
            PointerDispatchOptions {
                device: Some(keyboard),
                ..Default::default()
            },
        )
    };
    assert!(dispatch(&mut tree, KeyCode::Tab).consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(anchor));
    assert_eq!(tree.opening_id(content), Some(opening));
    assert_eq!(tree.presentation_seat(content), Some(tree.seat_stamp(seat)));
    assert!(!key(&mut tree, root, KeyCode::Escape, false).consumed);
    assert_eq!(tree.opening_id(content), Some(opening));
    assert!(dispatch(&mut tree, KeyCode::Escape).consumed);
    assert_eq!(tree.opening_id(content), None);
}

#[test]
fn tooltip_transfers_across_a_six_pixel_gap_within_the_warm_window() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (left, left_tip) = tooltip(&mut tree, root, 12.0);
    let (right, right_tip) = tooltip(&mut tree, root, 46.0);

    assert_eq!(hover(&mut tree, root, [25.0, 20.0]).target, Some(left));
    assert!(!tree.tick_tooltips(root, 0.44));
    assert!(tree.tick_tooltips(root, 0.02));
    assert!(tree.layers().contains(left_tip));
    assert_eq!(tree.state_attr(left_tip, "data-instant"), None);

    assert_eq!(hover(&mut tree, root, [43.0, 20.0]).target, Some(root));
    assert!(!tree.layers().contains(left_tip));
    assert!(!tree.layers().contains(right_tip));
    assert!(
        tree.surface_wake_demand(root, tree.frame_monotonic_ns())
            .demand
            .deadline_ns()
            .is_some()
    );
    let _ = tree.tick_animations(0.39);
    assert_eq!(hover(&mut tree, root, [58.0, 20.0]).target, Some(right));
    assert!(tree.layers().contains(right_tip));
    assert_eq!(tree.state_attr(right_tip, "data-instant"), Some("group"));

    assert_eq!(hover(&mut tree, root, [43.0, 20.0]).target, Some(root));
    assert!(!tree.layers().contains(right_tip));
    let _ = tree.tick_animations(0.401);
    assert!(!tree.has_active_animations());
    assert_eq!(hover(&mut tree, root, [58.0, 20.0]).target, Some(right));
    assert!(!tree.layers().contains(right_tip));
    assert!(tree.tick_tooltips(root, 0.46));
    assert!(tree.layers().contains(right_tip));
    assert_eq!(tree.state_attr(right_tip, "data-instant"), None);
}

#[test]
fn an_interactive_tooltip_keeps_its_layer_when_its_body_is_pressed() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (anchor, content) = tooltip(&mut tree, root, 24.0);
    let mut spec = Tooltip::new(content);
    spec.interactive = true;
    tree.set_tooltip(anchor, Some(spec)).unwrap();

    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));
    let bounds = tree.visual_bounds(content).unwrap();
    let body = [bounds.x + 5.0, bounds.y + 5.0];
    assert_eq!(
        mouse(
            &mut tree,
            root,
            PointerPhase::Down(PointerButton::Primary),
            body
        )
        .target,
        Some(content)
    );
    assert!(tree.layers().contains(content));
    let _ = mouse(
        &mut tree,
        root,
        PointerPhase::Up(PointerButton::Primary),
        body,
    );
    let _ = tree.tick_tooltips(root, 1.0);
    assert!(tree.layers().contains(content));

    let _ = mouse(
        &mut tree,
        root,
        PointerPhase::Down(PointerButton::Primary),
        [125.0, 85.0],
    );
    assert!(!tree.layers().contains(content));
}

#[test]
fn touching_a_focusable_tooltip_button_completes_its_click_without_mouse_hover() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (anchor, content) = tooltip(&mut tree, root, 24.0);
    let button = box_at(
        &mut tree,
        Some(content),
        Rect::new(0.0, 0.0, 40.0, 16.0),
        true,
    );
    tree.set_event_actions(button, &[(EventKind::Click, ActionId(7))]);
    let mut spec = Tooltip::new(content);
    spec.interactive = true;
    tree.set_tooltip(anchor, Some(spec)).unwrap();

    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));
    let bounds = tree.visual_bounds(button).unwrap();
    let point = [bounds.x + 5.0, bounds.y + 5.0];
    let pointer = PointerId::Touch(1);
    let button_press = PointerButton::Primary;
    let down = PointerPhase::Down(button_press).at(pointer, point);
    assert_eq!(
        tree.dispatch(root, down, Default::default()).target,
        Some(button)
    );
    assert_eq!(tree.focused(), Some(button));
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));
    let _ = tree.tick_animations(0.5);
    let _ = tree.tick_tooltips(root, 0.5);
    assert!(tree.layers().contains(content));
    let up = PointerPhase::Up(button_press).at(pointer, point);
    let _ = tree.dispatch(root, up, Default::default());
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(7),
            ..
        }]
    ));

    tree.set_focus(None);
    assert!(tree.tick_tooltips(root, 0.0));
    assert!(!tree.layers().contains(content));
}

#[test]
fn semantic_click_and_gamepad_confirm_dismiss_the_triggers_tooltip() {
    use fret_core::{ActiveInputDevice, SeatId};

    for semantic in [false, true] {
        let mut tree = UiTree::new();
        let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
        let (anchor, content) = tooltip(&mut tree, root, 24.0);
        tree.set_event_actions(anchor, &[(EventKind::Click, ActionId(7))]);
        assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
        assert!(tree.layers().contains(content));
        if semantic {
            assert!(tree.activate_semantic(root, anchor));
        } else {
            assert!(
                tree.dispatch(
                    root,
                    InputEvent::Confirm {
                        device: ActiveInputDevice::Gamepad,
                        seat: SeatId::PRIMARY
                    },
                    Default::default()
                )
                .consumed
            );
        }
        assert!(matches!(
            tree.pending_actions(),
            [UiAction::Trigger {
                action: ActionId(7),
                ..
            }]
        ));
        assert!(!tree.tick_tooltips(root, 1.0));
        assert!(!tree.layers().contains(content));
    }
}

#[test]
fn an_already_warm_group_marks_a_zero_delay_tooltip_as_instant() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (_, left_tip) = tooltip(&mut tree, root, 12.0);
    let (right, right_tip) = tooltip(&mut tree, root, 46.0);
    let mut spec = Tooltip::new(right_tip);
    spec.dwell_seconds = 0.0;
    tree.set_tooltip(right, Some(spec)).unwrap();
    let _ = hover(&mut tree, root, [25.0, 20.0]);
    assert!(tree.tick_tooltips(root, 0.5));
    assert!(tree.layers().contains(left_tip));
    let _ = hover(&mut tree, root, [58.0, 20.0]);
    assert_eq!(tree.state_attr(right_tip, "data-instant"), Some("group"));
}

#[test]
fn window_refocus_does_not_show_the_keyboard_focused_tooltip_again() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (_, left_tip) = tooltip(&mut tree, root, 12.0);
    let (right, right_tip) = tooltip(&mut tree, root, 46.0);
    let _ = key(&mut tree, root, KeyCode::Tab, false);
    let _ = key(&mut tree, root, KeyCode::Tab, false);
    assert_eq!(tree.focused(), Some(right));
    assert!(tree.layers().contains(right_tip));

    for focused in [false, true] {
        let _ = tree.dispatch(root, InputEvent::WindowFocus(focused), Default::default());
        assert!(!tree.tick_tooltips(root, 1.0));
        assert!(!tree.layers().contains(right_tip));
    }
    assert_eq!(tree.focused(), Some(right));
    let _ = key(&mut tree, root, KeyCode::Tab, true);
    assert!(tree.layers().contains(left_tip));

    let modal = box_at(&mut tree, None, Rect::new(70.0, 0.0, 60.0, 60.0), true);
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(tree.close_layer(modal));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    assert!(tree.focus_visible());
    for focused in [false, true] {
        let _ = tree.dispatch(root, InputEvent::WindowFocus(focused), Default::default());
        assert!(!tree.tick_tooltips(root, 1.0));
        assert!(!tree.layers().contains(left_tip));
    }
}

#[test]
fn window_refocus_suppresses_tooltips_from_multiple_seats() {
    use fret_core::{ActiveInputDevice, NavDirection, SeatId};

    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (left, left_tip) = tooltip(&mut tree, root, 12.0);
    let (right, right_tip) = tooltip(&mut tree, root, 46.0);
    let auxiliary = SeatId(1);
    let _ = key(&mut tree, root, KeyCode::Tab, false);
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat: auxiliary,
        },
        Default::default(),
    );
    assert!(tree.navigate_focus_for_seat(root, auxiliary, right));
    assert_eq!(tree.focused(), Some(left));
    assert!(tree.focus_visible_for_seat(auxiliary));
    for focused in [false, true] {
        let _ = tree.dispatch(root, InputEvent::WindowFocus(focused), Default::default());
    }
    let _ = tree.tick_tooltips(root, 1.0);
    assert!(!tree.layers().contains(left_tip));
    assert!(!tree.layers().contains(right_tip));
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    let _ = tree.tick_tooltips(root, 1.0);
    assert!(!tree.layers().contains(right_tip));
}

#[test]
fn tooltip_bridge_keeps_the_layer_open_and_passes_pointer_input_to_the_control_below() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.pointer_filter = PointerFilter::IgnoreSelf)
        .unwrap();
    let underlying = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 36.0, 140.0, 64.0),
        true,
    );
    let action = ActionId(7);
    tree.set_event_actions(underlying, &[(EventKind::Click, action)]);
    let (anchor, content) = tooltip(&mut tree, root, 24.0);

    assert_eq!(hover(&mut tree, root, [35.0, 20.0]).target, Some(anchor));
    assert!(tree.tick_tooltips(root, 0.46));
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));
    let popup = tree.visual_bounds(content).unwrap();
    let midway = [35.0, (28.0 + popup.y) * 0.5];
    assert_eq!(hover(&mut tree, root, midway).target, None);
    assert!(tree.layers().contains(content));
    assert!(!tree.pseudo_state(anchor).contains(PseudoState::HOVERED));
    let _ = tree.tick_animations(0.0);
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert!(!tree.layers().contains(content));
    assert_eq!(hover(&mut tree, root, [35.0, 20.0]).target, Some(anchor));
    assert!(tree.layers().contains(content));
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));

    let within_popup = [popup.x + 5.0, popup.y + 5.0];
    assert_eq!(tree.hit_test(root, within_popup), Some(underlying));
    assert_eq!(
        hover(&mut tree, root, within_popup).target,
        Some(underlying)
    );
    assert!(tree.layers().contains(content));
    assert!(!tree.pseudo_state(content).contains(PseudoState::HOVERED));

    assert_eq!(
        hover(&mut tree, root, [110.0, within_popup[1]]).target,
        Some(underlying)
    );
    assert!(!tree.layers().contains(content));
    assert_eq!(hover(&mut tree, root, [35.0, 20.0]).target, Some(anchor));
    assert!(tree.layers().contains(content));
    tree.layout(LayoutPass::new(ViewportMetrics::new([140.0, 100.0])));
    assert_eq!(
        hover(&mut tree, root, within_popup).target,
        Some(underlying)
    );
    let primary = PointerButton::Primary;
    assert!(mouse(&mut tree, root, PointerPhase::Down(primary), within_popup).consumed);
    assert!(!tree.layers().contains(content));
    assert!(mouse(&mut tree, root, PointerPhase::Up(primary), within_popup).consumed);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { source, action: fired, .. }]
        if *source == underlying && *fired == action)
    );
}

#[test]
fn tab_opens_the_focused_tooltip_immediately_and_escape_suppresses_it() {
    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 140.0, 100.0), false);
    let (left, left_tip) = tooltip(&mut tree, root, 12.0);
    let (right, right_tip) = tooltip(&mut tree, root, 46.0);

    assert!(tree.set_focus_in(root, left));
    assert!(!tree.focus_visible());
    assert!(!tree.tick_tooltips(root, 0.46));
    assert!(!tree.layers().contains(left_tip));

    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    assert_eq!(tree.focused(), Some(right));
    assert!(tree.focus_visible());
    assert!(tree.layers().contains(right_tip));

    let _ = key(&mut tree, root, KeyCode::Escape, false);
    assert_eq!(tree.focused(), Some(right));
    assert!(!tree.layers().contains(right_tip));
    assert!(!tree.tick_tooltips(root, 1.0));

    assert!(key(&mut tree, root, KeyCode::Tab, true).consumed);
    assert_eq!(tree.focused(), Some(left));
    assert!(tree.layers().contains(left_tip));
    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    assert_eq!(tree.focused(), Some(right));
    assert!(!tree.layers().contains(left_tip));
    assert!(tree.layers().contains(right_tip));
}

#[test]
fn a_focused_tooltip_parks_until_its_mount_has_overlay_capacity() {
    use std::sync::Arc;

    use fret_core::WakeDemand;

    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 120.0), false);
    let (anchor, content) = tooltip(&mut tree, root, 60.0);
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(root, Arc::downgrade(&lifetime), 0, 1)
        .unwrap();
    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    assert_eq!(tree.focused(), Some(anchor));
    assert!(tree.focus_visible());
    let _ = tree.tick_tooltips(root, 0.0);
    assert!(!tree.layers().contains(content));
    assert_eq!(
        tree.surface_wake_demand(root, 10).demand,
        WakeDemand::Parked
    );
    assert!(!tree.has_active_animations());

    tree.set_mount_interaction_limits(root, Arc::downgrade(&lifetime), 1, 1)
        .unwrap();
    assert_eq!(
        tree.surface_wake_demand(root, 30).demand,
        WakeDemand::OneShotDeadline { deadline_ns: 30 }
    );
    assert!(tree.tick_tooltips(root, 0.0));
    assert!(tree.layers().contains(content));
    assert_eq!(
        tree.surface_wake_demand(root, 30).demand,
        WakeDemand::Parked
    );
}

#[test]
fn focused_tooltip_and_anchored_popup_detach_in_the_round_corner() {
    use fret_core::{
        Transform2d,
        behaviors::{Layer, LayerKind, PlacementTarget},
        semantics::SemanticsActions,
    };
    use fret_render::Corners;

    let mut tree = UiTree::new();
    let root = box_at(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 120.0), false);
    let clip = box_at(
        &mut tree,
        Some(root),
        Rect::new(0.0, 0.0, 80.0, 80.0),
        false,
    );
    tree.node_mut(clip)
        .unwrap()
        .edit_style(|style| {
            style.clip_children = true;
            style.corners = Corners::all(40.0);
        })
        .unwrap();
    let anchor = box_at(&mut tree, Some(clip), Rect::new(18.0, 18.0, 4.0, 4.0), true);
    let tip = box_at(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 16.0), false);
    let popup = box_at(&mut tree, None, Rect::new(0.0, 0.0, 36.0, 24.0), false);
    tree.set_tooltip(anchor, Some(Tooltip::new(tip))).unwrap();
    let layout =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
    layout(&mut tree);
    assert!(key(&mut tree, root, KeyCode::Tab, false).consumed);
    assert_eq!(tree.focused(), Some(anchor));
    assert!(tree.layers().contains(tip));
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.placement_target = Some(PlacementTarget::Anchor(anchor));
            layer.hide_when_detached = true;
        }),
    )
    .unwrap();
    layout(&mut tree);
    assert!(tree.layer_placement(popup).is_some());
    assert!(tree.layer_placement(tip).is_some());
    let translate = |tree: &mut UiTree, value| {
        tree.node_mut(anchor)
            .unwrap()
            .set_transform(Transform2d {
                translate: [value; 2],
                ..Default::default()
            })
            .unwrap()
    };
    translate(&mut tree, -17.0);
    tree.reconcile_pointer_hover(root);
    assert!(!tree.layers().contains(popup));
    assert!(!tree.layers().contains(tip));
    assert_eq!(
        tree.visual_bounds(anchor),
        Some(Rect::new(1.0, 1.0, 4.0, 4.0))
    );
    assert_eq!(tree.focused(), Some(anchor));
    assert!(!tree.tick_tooltips(root, 0.5));
    assert!(!tree.run_semantic_navigation(root, anchor, SemanticsActions::SHOW_TOOLTIP, None));

    translate(&mut tree, -9.0);
    assert!(tree.tick_tooltips(root, 0.0));
    assert!(tree.layers().contains(tip));
}
