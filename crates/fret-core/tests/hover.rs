use fret_core::EventKind;
use fret_core::behaviors::{
    Curve, Layer, LayerKind, MotionProperty, Placement, PlacementSide, TransitionSpec,
};
use fret_core::input::{PointerDispatchOptions, PointerPhase};
use fret_core::layout::{Display, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::{
    ActionId, ActiveInputDevice, CursorIcon, DispatchOptions, FocusMode, InputDeviceId, InputEvent,
    NavDirection, NodeId, NodeKind, NodeStyle, PointerButton, PointerFilter, PointerId,
    PseudoState, ScrollPhase, SeatId, Transform2d, UiAction, UiTree,
};
use fret_render::{BorderWidths, Color, Rect};

const MOUSE: PointerId = PointerId::Mouse;

#[test]
fn physical_pointer_hover_survives_another_devices_leave_and_cancel() {
    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    for root in [first, second] {
        tree.node_mut(root)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
            .unwrap();
    }
    let dispatch = |tree: &mut UiTree, root, device, event| {
        let _ = tree.dispatch_with_pointer_options(
            root,
            event,
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
    };
    let a = InputDeviceId(1);
    let b = InputDeviceId(2);
    let moved = || PointerPhase::Move([12.0, 0.0]).at(MOUSE, [5.0; 2]);
    dispatch(&mut tree, first, a, moved());
    dispatch(&mut tree, second, b, moved());
    assert!(hovered(&tree, first) && hovered(&tree, second));
    assert_eq!(tree.pointer_hit_in_for_device(first, a, MOUSE), Some(first));
    assert_eq!(tree.pointer_hit_in_for_device(first, b, MOUSE), None);
    assert!(tree.pointer_hovers_for_device(b, MOUSE, second));
    dispatch(&mut tree, first, b, InputEvent::PointerLeave { id: MOUSE });
    dispatch(
        &mut tree,
        second,
        a,
        InputEvent::PointerCancel { id: MOUSE },
    );
    assert!(hovered(&tree, first) && hovered(&tree, second));
    dispatch(&mut tree, first, a, InputEvent::PointerLeave { id: MOUSE });
    assert!(!hovered(&tree, first) && hovered(&tree, second));
    dispatch(
        &mut tree,
        second,
        b,
        InputEvent::PointerCancel { id: MOUSE },
    );
    assert!(!hovered(&tree, second));

    dispatch(&mut tree, first, a, moved());
    dispatch(&mut tree, first, b, moved());
    dispatch(&mut tree, first, a, InputEvent::PointerLeave { id: MOUSE });
    assert!(hovered(&tree, first));
    assert!(!tree.pointer_hovers_for_device(a, MOUSE, first));
    assert!(tree.pointer_hovers_for_device(b, MOUSE, first));
    dispatch(&mut tree, first, b, InputEvent::PointerLeave { id: MOUSE });
    assert!(!hovered(&tree, first));

    let allocations = allocation_counter::measure(|| {
        for _ in 0..8 {
            dispatch(&mut tree, first, a, moved());
            dispatch(&mut tree, second, b, moved());
            dispatch(&mut tree, first, a, InputEvent::PointerLeave { id: MOUSE });
            dispatch(&mut tree, second, b, InputEvent::PointerLeave { id: MOUSE });
        }
    });
    assert_eq!(allocations.count_total, 0);
}

fn hover(tree: &mut UiTree, root: NodeId, point: [f32; 2]) {
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([12.0, 0.0]).at(MOUSE, point),
        Default::default(),
    );
}

fn hovered(tree: &UiTree, id: NodeId) -> bool {
    tree.pseudo_state(id).contains(PseudoState::HOVERED)
}

fn layer(id: NodeId, kind: LayerKind) -> Layer {
    Layer::new(id, kind)
}

fn assert_submenu_corridor_retires_on_modality_change(modality: ActiveInputDevice) {
    for tick in [true, false] {
        let mut tree = UiTree::new();
        let mut spawn = |size: [f32; 2]| {
            tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(size[0]);
                    style.height = Length::Px(size[1]);
                }),
            )
        };
        let surface = spawn([200.0, 120.0]);
        let menu = spawn([30.0, 25.0]);
        let anchor = spawn([30.0, 20.0]);
        let submenu = spawn([60.0, 40.0]);
        tree.append_child(menu, anchor).unwrap();
        tree.open_layer(surface, layer(menu, LayerKind::Menu))
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 120.0])));
        tree.open_layer(
            surface,
            layer(submenu, LayerKind::Menu).with(|layer| {
                layer.parent_layer = Some(menu);
                layer.anchor = Some(anchor);
                layer.placement = Some(Placement {
                    side: PlacementSide::Right,
                    gap: 56.0,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 120.0])));
        let anchor_bounds = tree.visual_bounds(anchor).unwrap();
        let aim = [
            anchor_bounds.x + anchor_bounds.width - 1.0,
            anchor_bounds.y + 10.0,
        ];
        let gap = [aim[0] + 20.0, aim[1]];
        let next = [gap[0] + 20.0, aim[1]];
        for point in [gap, next] {
            assert_eq!(tree.hit_test(surface, point), None);
        }
        let mouse_move = |tree: &mut UiTree, point| {
            tree.dispatch(
                surface,
                PointerPhase::Move([20.0, 0.0]).at(MOUSE, point),
                Default::default(),
            )
        };
        assert_eq!(mouse_move(&mut tree, aim).target, Some(anchor));
        assert_eq!(mouse_move(&mut tree, gap).target, Some(anchor));
        assert!(tree.pointer_hovers(MOUSE, anchor));

        let switch = match modality {
            ActiveInputDevice::Gamepad => InputEvent::Navigate {
                device: modality,
                direction: NavDirection::Up,
                seat: SeatId::PRIMARY,
            },
            ActiveInputDevice::Pen => {
                PointerPhase::Move([0.0, 2.0]).at(PointerId::Pen(1), [180.0, 100.0])
            }
            ActiveInputDevice::Touch => {
                PointerPhase::Down(PointerButton::Primary).at(PointerId::Touch(1), [180.0, 100.0])
            }
            _ => unreachable!(),
        };
        let _ = tree.dispatch(surface, switch, Default::default());
        assert_eq!(tree.active_input_device(), modality);
        assert!(!tree.pointer_hovers(MOUSE, anchor));
        assert!(tree.layer_open_generation(submenu).is_some());
        if tick {
            let _ = tree.tick_animations(0.01);
        }
        assert_eq!(
            mouse_move(&mut tree, next).target,
            None,
            "{modality:?}, tick={tick}"
        );
        assert_eq!(tree.active_input_device(), ActiveInputDevice::Mouse);
        assert_eq!(tree.pointer_hit_in(surface, MOUSE), None);
        assert!(!tree.pointer_hovers(MOUSE, anchor));
    }
}

#[test]
fn gamepad_input_retires_the_mouse_submenu_corridor() {
    assert_submenu_corridor_retires_on_modality_change(ActiveInputDevice::Gamepad);
}

#[test]
fn pen_input_retires_the_mouse_submenu_corridor() {
    assert_submenu_corridor_retires_on_modality_change(ActiveInputDevice::Pen);
}

#[test]
fn touch_down_retires_the_mouse_submenu_corridor() {
    assert_submenu_corridor_retires_on_modality_change(ActiveInputDevice::Touch);
}

#[test]
fn border_edits_reconcile_a_stationary_pointer_inside_the_child_clip() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.clip_children = true),
    );
    let child = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for id in [root, child] {
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0))
            .unwrap();
    }
    tree.node_mut(child)
        .unwrap()
        .set_cursor(Some(CursorIcon::Pointer))
        .unwrap();
    hover(&mut tree, root, [4.0, 20.0]);
    assert!(hovered(&tree, child));

    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| {
            style.paint_border = Some(BorderWidths([5.0, 0.0, 0.0, 0.0]));
        })
        .unwrap();
    tree.reconcile_active_pointer_hover();
    assert!(!hovered(&tree, child));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Default);

    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.paint_border = None)
        .unwrap();
    tree.reconcile_active_pointer_hover();
    assert!(hovered(&tree, child));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Pointer);

    tree.node_mut(root)
        .unwrap()
        .set_border(5.0, Color::BLACK)
        .unwrap();
    tree.reconcile_active_pointer_hover();
    assert!(!hovered(&tree, child));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Default);
}

#[test]
fn wheel_updates_stationary_hover_cursor_and_only_changed_ancestry() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.height = Length::Px(20.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let [first, second] = [CursorIcon::Grab, CursorIcon::Help].map(|cursor| {
        let id = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(20.0);
                style.flex_shrink = 0.0;
            }),
        );
        tree.append_child(root, id).unwrap();
        tree.node_mut(id)
            .and_then(|mut node| node.set_cursor(Some(cursor)))
            .unwrap();
        id
    });
    tree.set_event_actions(root, &[(EventKind::PointerLeave, ActionId(10))]);
    tree.set_event_actions(first, &[(EventKind::PointerLeave, ActionId(11))]);
    tree.set_event_actions(
        second,
        &[
            (EventKind::PointerEnter, ActionId(12)),
            (EventKind::Click, ActionId(13)),
        ],
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([50.0, 20.0])));
    hover(&mut tree, root, [5.0, 5.0]);
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Grab);
    assert!(hovered(&tree, first));
    let _ = tree.dispatch(
        root,
        PointerPhase::Wheel([0.0, 20.0], Default::default()).at(MOUSE, [5.0, 5.0]),
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Help);
    assert!(hovered(&tree, root) && hovered(&tree, second));
    assert!(!hovered(&tree, first));
    let actions = tree
        .drain_actions()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            other => panic!("unexpected action {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(actions, [ActionId(11), ActionId(12)]);
}

#[test]
fn stationary_menu_hover_tracks_filtered_scroll_without_moving_focus() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.height = Length::Px(20.0);
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let [first, second, third] = [(); 3].map(|()| {
        tree.spawn_child(
            panel,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(50.0);
                style.height = Length::Px(20.0);
                style.flex_shrink = 0.0;
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap()
    });
    tree.open_layer(surface, layer(panel, LayerKind::Menu))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])));
    assert!(tree.set_focus_for_seat(surface, fret_core::SeatId::PRIMARY, first));
    let bounds = tree.visual_bounds(panel).unwrap();
    let point = [bounds.x + 5.0, bounds.y + 5.0];
    let filter = |id, _| id != third;
    let options = DispatchOptions {
        hit_filter: Some(&filter),
        ..Default::default()
    };
    let _ = tree.dispatch(
        surface,
        PointerPhase::Move([0.0; 2]).at(MOUSE, point),
        options,
    );
    assert_eq!(tree.pointer_hit_in(surface, MOUSE), Some(first));

    let scroll = PointerPhase::TrackpadScroll([0.0, 20.0], Default::default(), ScrollPhase::Moved);
    assert!(
        tree.dispatch(surface, scroll.at(MOUSE, point), options)
            .consumed
    );
    assert_eq!(tree.pointer_hit_in(surface, MOUSE), Some(second));
    assert!(hovered(&tree, second) && !hovered(&tree, first));
    assert_eq!(tree.focused(), Some(first));

    assert!(tree.set_scroll_offset(panel, [0.0, 40.0]));
    tree.reconcile_active_pointer_hover();
    assert_eq!(tree.pointer_hit_in(surface, MOUSE), None);
    assert!(!hovered(&tree, second) && !hovered(&tree, third));
    tree.reconcile_pointer_hover_with_hit_filter(surface, Some(&filter));
    assert_eq!(tree.pointer_hit_in(surface, MOUSE), Some(panel));
    assert_eq!(tree.focused(), Some(first));
}

#[test]
fn layout_animation_and_availability_update_hover_until_the_pointer_leaves() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let mut style = NodeStyle::default().with(|style| {
        style.width = Length::Px(25.0);
        style.height = Length::Px(20.0);
        style.flex_shrink = 0.0;
    });
    let first = tree.spawn(NodeKind::Box, style.clone());
    let second = tree.spawn(NodeKind::Box, style.clone());
    tree.append_child(root, first).unwrap();
    tree.append_child(root, second).unwrap();
    let solve =
        |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    solve(&mut tree);
    hover(&mut tree, root, [5.0, 25.0]);
    assert!(hovered(&tree, second));
    style.height = Length::Px(30.0);
    tree.node_mut(first)
        .and_then(|mut node| node.set_style(style))
        .unwrap();
    solve(&mut tree);
    assert!(hovered(&tree, first));
    assert!(!hovered(&tree, second));
    tree.set_transitions(
        first,
        &[(
            MotionProperty::TranslateX,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    tree.node_mut(first)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [60.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    assert!(tree.tick_animations(0.5));
    assert!(!hovered(&tree, first));
    tree.node_mut(first)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    solve(&mut tree);
    hover(&mut tree, root, [5.0, 5.0]);
    assert!(hovered(&tree, second));
    tree.set_pseudo_state(second, PseudoState::DISABLED, true);
    assert!(!hovered(&tree, second));
    tree.set_pseudo_state(second, PseudoState::DISABLED, false);
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    tree.node_mut(second)
        .and_then(|mut node| {
            node.edit_style(|style| style.pointer_filter = PointerFilter::IgnoreTree)
        })
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert!(!hovered(&tree, second));
    tree.node_mut(second)
        .and_then(|mut node| node.edit_style(|style| style.pointer_filter = PointerFilter::Pass))
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    tree.node_mut(second)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    assert!(!hovered(&tree, second));
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: MOUSE },
        Default::default(),
    );
    tree.node_mut(second)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
        .unwrap();
    solve(&mut tree);
    assert!(!hovered(&tree, root) && !hovered(&tree, second));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Default);
}

#[test]
fn passive_layer_preserves_its_trigger_and_closing_a_menu_unmasks_it() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trigger = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, trigger).unwrap();
    tree.node_mut(trigger)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 30.0, 30.0)))
        .unwrap();
    tree.set_event_actions(trigger, &[(EventKind::PointerLeave, ActionId(1))]);
    tree.node_mut(trigger)
        .and_then(|mut node| node.set_cursor(Some(CursorIcon::Help)))
        .unwrap();
    hover(&mut tree, root, [5.0, 5.0]);
    let tooltip = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreTree;
        }),
    );
    tree.node_mut(tooltip)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 50.0, 30.0)))
        .unwrap();
    tree.open_layer(
        root,
        layer(tooltip, LayerKind::Persistent).with(|layer| {
            layer.anchor = Some(trigger);
        }),
    )
    .unwrap();
    assert!(hovered(&tree, trigger));
    assert!(tree.pending_actions().is_empty());
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(MOUSE, [5.0, 5.0]),
        Default::default(),
    );
    assert_eq!(tree.pointer_capture(MOUSE).unwrap().target, trigger);
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(menu)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 30.0, 30.0)))
        .unwrap();
    tree.open_layer(root, layer(menu, LayerKind::Menu)).unwrap();
    assert!(hovered(&tree, menu));
    assert!(!hovered(&tree, trigger));
    assert!(tree.pointer_capture(MOUSE).is_none());
    let _ = tree.close_layer(menu);
    assert!(hovered(&tree, trigger));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Help);
    tree.set_click_action(trigger, Some(ActionId(2)));
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Up(PointerButton::Primary).at(MOUSE, [5.0, 5.0]),
            Default::default()
        )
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
fn newly_covering_sibling_retires_stationary_capture_without_clicking() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, first).unwrap();
    tree.append_child(root, second).unwrap();
    tree.node_mut(first)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(second)
        .and_then(|mut node| node.set_bounds(Rect::new(20.0, 0.0, 20.0, 20.0)))
        .unwrap();
    let primary = PointerButton::Primary;
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(primary).at(MOUSE, [5.0, 5.0]),
        Default::default(),
    );
    assert_eq!(tree.pointer_capture(MOUSE).unwrap().target, first);
    tree.node_mut(second)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [-20.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    assert!(tree.pointer_capture(MOUSE).is_some());
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    assert!(tree.pointer_capture(MOUSE).is_none());
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(primary).at(MOUSE, [5.0, 5.0]),
        Default::default(),
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn stationary_hover_stays_frozen_during_a_locked_explicit_capture() {
    use fret_core::{CursorIcon, PointerFilter, input::PointerCapture};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let control = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )
        .unwrap();
    let label = tree
        .spawn_child(control, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let covering = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for id in [control, label] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
            .unwrap();
    }
    tree.node_mut(covering)
        .and_then(|mut node| node.set_bounds(Rect::new(20.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.set_event_actions(control, &[(EventKind::PointerLeave, ActionId(1))]);
    tree.set_event_actions(covering, &[(EventKind::PointerEnter, ActionId(2))]);
    hover(&mut tree, root, [5.0, 5.0]);
    assert!(hovered(&tree, control));
    let capture = PointerCapture {
        id: MOUSE,
        target: control,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    tree.node_mut(covering)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [-20.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    for _ in 0..2 {
        tree.reconcile_pointer_hover(root);
        assert_eq!(tree.pointer_capture(MOUSE), Some(capture));
        assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Grabbing);
        assert!(hovered(&tree, control));
        assert!(!hovered(&tree, covering));
        assert!(tree.pending_actions().is_empty());
    }
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Primary).at(MOUSE, [5.0, 5.0]),
        Default::default(),
    );
    assert!(hovered(&tree, covering));
    assert!(!hovered(&tree, control));
}

#[test]
fn disabled_cursor_survives_stationary_reconciliation_and_foreign_cancel() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| s.cursor = Some(CursorIcon::NotAllowed)),
        )
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
        .unwrap();
    tree.node_mut(child)
        .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
        .unwrap();
    tree.set_event_actions(child, &[(EventKind::PointerEnter, ActionId(2))]);
    hover(&mut tree, root, [5.0; 2]);
    assert!(hovered(&tree, child));
    drop(tree.drain_actions());
    let _ = tree.dispatch(
        other,
        InputEvent::PointerCancel { id: MOUSE },
        Default::default(),
    );
    assert!(hovered(&tree, child));
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::Grab);
    tree.set_pseudo_state(child, PseudoState::DISABLED, true);
    assert!(!hovered(&tree, child));
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.cursor_icon(MOUSE), CursorIcon::NotAllowed);
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn geometry_batch_reports_only_changes_in_the_final_stationary_hit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let second = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(first)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(second)
        .and_then(|mut node| node.set_bounds(Rect::new(25.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.set_event_actions(first, &[(EventKind::PointerLeave, ActionId(41))]);
    tree.set_event_actions(second, &[(EventKind::PointerEnter, ActionId(42))]);
    hover(&mut tree, root, [5.0, 5.0]);

    let cover = Transform2d {
        translate: [-25.0, 0.0],
        ..Default::default()
    };
    for _ in 0..32 {
        tree.node_mut(second)
            .and_then(|mut node| node.set_transform(cover))
            .unwrap();
        tree.node_mut(second)
            .and_then(|mut node| node.set_transform(Transform2d::default()))
            .unwrap();
    }
    assert!(tree.pending_actions().is_empty());
    assert!(hovered(&tree, first));
    tree.reconcile_pointer_hover(root);
    assert!(tree.pending_actions().is_empty());

    tree.node_mut(second)
        .and_then(|mut node| node.set_transform(cover))
        .unwrap();
    let _ = tree.tick_animations(0.0);
    assert!(hovered(&tree, second));
    assert!(matches!(
        tree.pending_actions(),
        [
            UiAction::Trigger {
                action: ActionId(41),
                ..
            },
            UiAction::Trigger {
                action: ActionId(42),
                ..
            },
        ]
    ));
}
