use fret_core::behaviors::{
    Animation, AnimationFill, AnimationIterations, Curve, FocusCause, FocusDirection,
    FocusRecovery, FocusScope, FocusStep, KeyframeTrack, Layer, LayerKind, MotionProperty,
    NavNeighbors, NavTarget, Placement, PlacementSide, PlacementTarget, RovingFocus, SelectionMode,
    SelectionModel, SelectionOp, SpringState, TransitionSpec, compute_placement,
};
use fret_core::input::{KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{Display, LayoutPass, Overflow, ViewportMetrics};
use fret_core::semantics::SemanticsNode;
use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, DirtyFlags, EventKind, InputEvent, NavDirection,
    NodeId, NodeKind, NodeStyle, PseudoState, SeatId, Transform2d, UiAction, UiTree, UiValue,
};
use fret_render::{Color, Rect};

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

fn navigate(tree: &mut UiTree, root: NodeId, direction: NavDirection) {
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            seat: fret_core::SeatId::PRIMARY,
            direction,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
}

fn placed_layer_with_fade(iterations: AnimationIterations) -> (UiTree, NodeId, Layer) {
    use std::sync::Arc;

    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let layer = Layer::new(popup, LayerKind::Popover).with(|layer| {
        layer.placement_target = Some(PlacementTarget::ViewportCenter);
    });
    let fade = |from: f64, to: f64| {
        vec![
            KeyframeTrack::new(
                MotionProperty::Opacity,
                vec![(0.0, from.into()), (1.0, to.into())],
            )
            .unwrap(),
        ]
    };
    tree.park_layer(popup).unwrap();
    tree.defer_animation(
        popup,
        Animation {
            iterations,
            tracks: fade(0.0, 1.0),
            ..Animation::default()
        },
        ChangeSource::Gamepad,
        SeatId(2),
    );
    tree.set_exit_animation(
        popup,
        Some(Arc::new(Animation {
            tracks: fade(1.0, 0.0),
            ..Animation::default()
        })),
    );
    tree.open_layer(surface, layer).unwrap();
    (tree, surface, layer)
}

fn place_fading_layer(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
}

fn opacity(tree: &UiTree, node: NodeId) -> f32 {
    tree.style(node).unwrap().opacity
}

#[test]
fn shadow_transitions_and_keyframes_edit_only_their_primary_slots() {
    let mut style = NodeStyle::default();
    for (name, value) in [
        (
            "box-shadow",
            "0 1px 2px #000, inset 0 1px #fff, 3px 4px #f00".into(),
        ),
        ("inset-shadow-spread", 1.into()),
    ] {
        assert!(style.apply_property(name, &value));
    }
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::Box, style);
    let spec = TransitionSpec {
        duration: 1.0,
        curve: Curve::Linear,
    };
    tree.set_transitions(
        id,
        &[
            (MotionProperty::ShadowBlur, spec),
            (MotionProperty::ShadowOffset, spec),
            (MotionProperty::ShadowColor, spec),
        ],
    );
    for (name, value) in [
        ("shadow-blur", 6.into()),
        ("shadow-offset", [4.0, 7.0].into()),
        ("shadow-color", Color::WHITE.into()),
    ] {
        assert!(tree.node_mut(id).unwrap().apply_property(name, &value));
    }
    let bevel = KeyframeTrack::new(
        MotionProperty::InsetShadowOffsetY,
        vec![(0.0, 1.into()), (1.0, (-3).into())],
    )
    .unwrap();
    tree.set_animation(
        id,
        Some(Animation {
            tracks: vec![bevel],
            ..Default::default()
        }),
    );
    tree.clear_dirty();
    assert!(tree.tick_animations(0.5));
    assert_eq!(tree.dirty_flags(id), DirtyFlags::PAINT);
    let list = tree.style(id).unwrap().decoration.unwrap().shadows;
    assert_eq!((list[0].blur, list[0].offset), (4.0, [2.0, 4.0]));
    assert_eq!(list[0].color, Color::from_linear(0.5, 0.5, 0.5, 1.0));
    assert_eq!((list[1].offset, list[1].spread), ([0.0, -1.0], 1.0));
    assert_eq!(list[1].color, Color::WHITE);
    assert_eq!(list[2].offset, [3.0, 4.0]);
    assert!(tree.tick_animations(0.5));
    let list = tree.style(id).unwrap().decoration.unwrap().shadows;
    assert_eq!(
        (list[0].blur, list[0].offset, list[0].color),
        (6.0, [4.0, 7.0], Color::WHITE)
    );
    assert_eq!(list[1].offset, [0.0, 1.0]);
    assert_eq!(list[2].offset, [3.0, 4.0]);
}

fn exit_halfway(tree: &mut UiTree, popup: NodeId) {
    assert!(tree.start_exit_for_seat(popup, ChangeSource::Gamepad, SeatId(1)));
    assert!(tree.tick_animations(0.5));
    assert_eq!(opacity(tree, popup), 0.5);
}

#[test]
fn reduced_motion_holds_the_authored_frame_of_a_resumed_infinite_entrance() {
    let (mut tree, _, layer) = placed_layer_with_fade(AnimationIterations::Infinite);
    exit_halfway(&mut tree, layer.root);
    tree.cancel_exit(layer.root);
    place_fading_layer(&mut tree);
    assert_eq!(opacity(&tree, layer.root), 0.5);

    tree.set_reduced_motion(true);
    assert_eq!(opacity(&tree, layer.root), 0.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn closing_before_reopen_placement_discards_the_exit_sample() {
    let (mut tree, surface, layer) = placed_layer_with_fade(Animation::default().iterations);
    place_fading_layer(&mut tree);
    let _ = tree.tick_animations(1.0);
    exit_halfway(&mut tree, layer.root);
    tree.cancel_exit(layer.root);
    assert!(tree.close_layer(layer.root));
    let _ = tree.tick_animations(1.0);
    assert!(!tree.layers().contains(layer.root));

    tree.open_layer(surface, layer).unwrap();
    place_fading_layer(&mut tree);
    assert_eq!(opacity(&tree, layer.root), 0.0);
}

#[test]
fn a_second_exit_starts_from_the_pending_or_live_entrance_sample() {
    for after_layout in [false, true] {
        let (mut tree, surface, layer) = placed_layer_with_fade(Animation::default().iterations);
        place_fading_layer(&mut tree);
        let _ = tree.tick_animations(1.0);
        exit_halfway(&mut tree, layer.root);
        tree.open_layer(surface, layer).unwrap();
        let from = if after_layout {
            place_fading_layer(&mut tree);
            assert!(tree.tick_animations(0.25));
            assert_eq!(opacity(&tree, layer.root), 0.625);
            0.625
        } else {
            0.5
        };
        assert!(tree.start_exit(layer.root));
        assert_eq!(opacity(&tree, layer.root), from);
        assert!(tree.tick_animations(0.5));
        assert_eq!(opacity(&tree, layer.root), from * 0.5);
        let _ = tree.tick_animations(0.5);
        assert!(!tree.layers().contains(layer.root));

        tree.open_layer(surface, layer).unwrap();
        place_fading_layer(&mut tree);
        assert_eq!(opacity(&tree, layer.root), 0.0);
    }
}

#[test]
fn canceling_exit_keeps_a_pending_openers_seat_or_uses_the_new_openers_seat() {
    for pending in [true, false] {
        let (mut tree, _, layer) = placed_layer_with_fade(Animation::default().iterations);
        if !pending {
            place_fading_layer(&mut tree);
            let _ = tree.tick_animations(1.0);
        }
        exit_halfway(&mut tree, layer.root);
        let started = ActionId(1);
        tree.set_event_actions(layer.root, &[(EventKind::AnimationStart, started)]);
        let opener = (ChangeSource::Keyboard, SeatId(3));
        tree.with_cue_origin(opener, |tree| tree.cancel_exit(layer.root));
        tree.start_deferred_animation(layer.root);
        let expected = if pending {
            (ChangeSource::Gamepad, SeatId(2))
        } else {
            opener
        };
        assert!(
            matches!(tree.drain_actions().next(), Some(UiAction::Trigger {
            action, source_kind, seat, ..
        }) if action == started && (source_kind, seat) == expected)
        );
    }
}

#[test]
fn navigation_prefers_scrollers_and_obeys_links_scopes_and_focus_recovery() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scope = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    tree.append_child(root, scope).unwrap();
    tree.node_mut(scope)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 30.0)))
        .unwrap();
    let first = child(&mut tree, scope, Rect::new(0.0, 0.0, 10.0, 10.0));
    let second = child(&mut tree, scope, Rect::new(0.0, 40.0, 10.0, 10.0));
    let third = child(&mut tree, scope, Rect::new(0.0, 60.0, 10.0, 10.0));
    let outside = child(&mut tree, root, Rect::new(0.0, 12.0, 10.0, 10.0));
    tree.set_focus(Some(first));
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(second));
    assert_eq!(tree.scroll_offset(scope), [0.0, 20.0]);
    assert_eq!(tree.hit_test(root, [5.0, 25.0]), Some(second));
    tree.set_focus_scope(
        scope,
        Some(FocusScope {
            trap: true,
            remember_last: true,
            tab_order: vec![first, second, third],
            ..Default::default()
        }),
    );
    tree.set_focus(Some(outside));
    assert_eq!(tree.focused(), Some(second));

    tree.node_mut(third)
        .and_then(|mut node| node.set_key("third"))
        .unwrap();
    tree.set_nav_neighbors(
        second,
        Some(NavNeighbors {
            down: NavTarget::Block,
            right: NavTarget::Key("third".into()),
            ..Default::default()
        }),
    );
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(second));
    navigate(&mut tree, root, NavDirection::Right);
    assert_eq!(tree.focused(), Some(third));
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
    assert_eq!(tree.focused(), Some(first));
    tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(third),
        },
    );
    let _ = tree.remove_subtree(first);
    assert_eq!(tree.focused(), Some(third));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    let _ = tree
        .node_mut(third)
        .is_ok_and(|mut node| node.apply_property("display", &UiValue::Str("none".into())));
    assert_eq!(tree.style(third).unwrap().display, Display::None);
    assert_eq!(tree.focused(), Some(second));
    tree.set_pseudo_state(second, PseudoState::DISABLED, true);
    assert_eq!(tree.focused(), None);
}

#[test]
fn spacing_selection_and_roving_focus_are_headless() {
    let (rect, side) = compute_placement(
        Rect::new(91.0, 85.0, 7.0, 12.0),
        [30.0, 20.0],
        Rect::new(0.0, 0.0, 100.0, 100.0),
        Placement {
            gap: 5.0,
            ..Default::default()
        },
    );
    assert_eq!(
        (rect, side),
        (Rect::new(68.0, 60.0, 30.0, 20.0), PlacementSide::Above)
    );
    let rows = ["a", "b", "c"].map(fret_core::behaviors::RowKey::new);
    let mut selection = SelectionModel::new(SelectionMode::Multiple);
    assert!(selection.is_empty());
    assert_eq!(selection.anchor(), None);
    selection.select(rows[2].clone(), &rows, SelectionOp::Replace);
    selection.select(rows[0].clone(), &rows, SelectionOp::Extend);
    let mut selected: Vec<_> = selection.iter().map(|key| key.as_str()).collect();
    selected.sort_unstable();
    assert_eq!(selected, ["a", "b", "c"]);
    assert_eq!(selection.len(), 3);
    assert_eq!(selection.anchor(), Some(&rows[2]));
    selection.select(rows[1].clone(), &rows, SelectionOp::Toggle);
    assert!(!selection.contains("b"));
    assert_eq!(
        RovingFocus::step(
            &[1, 2, 3],
            Some(1),
            FocusStep {
                direction: FocusDirection::Backward,
                wrap: true
            }
        ),
        Some(3)
    );
}

#[test]
fn animations_stay_in_paint_and_obey_reduced_motion() {
    for damping in [0.4, 1.0, 1.7] {
        let mut spring = SpringState::new(0.0, 1.0);
        spring.advance(0.0, 0.5, damping);
        assert_eq!(spring.pos, 0.0);
        spring.advance(5.0, 0.5, damping);
        assert!((spring.pos - 1.0).abs() < 1e-4);
    }
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let spec = TransitionSpec {
        duration: 0.5,
        curve: Curve::Linear,
    };
    tree.set_transitions(
        node,
        &[
            (MotionProperty::Opacity, spec),
            (MotionProperty::TranslateX, spec),
        ],
    );
    tree.clear_dirty();
    assert!(!tree.has_dirty_visuals());
    assert!(!tree.has_active_animations());
    tree.node_mut(node)
        .and_then(|mut node| node.set_semantics(Some(SemanticsNode::default())))
        .unwrap();
    assert!(!tree.has_dirty_visuals());
    tree.clear_dirty();
    let _ = tree
        .node_mut(node)
        .is_ok_and(|mut node| node.apply_property("opacity", &UiValue::F64(0.0)));
    tree.node_mut(node)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [12.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.05));
    assert!(tree.has_dirty_visuals());
    assert!((tree.style(node).unwrap().opacity - 0.9).abs() < 1e-6);
    assert!((tree.transform(node).unwrap().translate[0] - 1.2).abs() < 1e-6);
    tree.set_reduced_motion(true);
    assert_eq!(tree.transform(node).unwrap().translate[0], 12.0);
    assert_eq!(tree.style(node).unwrap().opacity, 0.0);
    assert!(!tree.has_active_animations());
    assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT | DirtyFlags::HIT);
    assert!(!tree.tick_animations(0.1));
    assert!(!tree.has_active_animations());

    tree.set_animation(
        node,
        Some(Animation {
            duration: 0.25,
            iterations: AnimationIterations::Infinite,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Background,
                    vec![
                        (0.0, UiValue::Color(Color::BLACK)),
                        (1.0, UiValue::Color(Color::WHITE)),
                    ],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }),
    );
    let _ = tree.tick_animations(0.125);
    assert_eq!(tree.style(node).unwrap().background, Color::BLACK);
    assert!(!tree.tick_animations(0.125));
    assert!(!tree.has_active_animations());
    tree.set_reduced_motion(false);
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.125));
    assert_eq!(
        tree.style(node).unwrap().background,
        Color::from_linear(0.5, 0.5, 0.5, 1.0)
    );
}

#[test]
fn retargeting_a_physical_transition_preserves_velocity_beyond_authored_duration() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_transitions(
        node,
        &[(
            MotionProperty::TranslateX,
            TransitionSpec {
                duration: 0.01,
                curve: Curve::Spring {
                    response: 0.6,
                    damping: 0.8,
                },
            },
        )],
    );
    let target = |tree: &mut UiTree, offset| {
        tree.node_mut(node)
            .and_then(|mut node| {
                node.set_transform(Transform2d {
                    translate: [offset, 0.0],
                    ..Default::default()
                })
            })
            .unwrap();
    };
    let position = |tree: &UiTree| tree.transform(node).map_or(0.0, |t| t.translate[0]);
    target(&mut tree, 100.0);
    assert!(tree.tick_animations(0.05));
    let earlier = position(&tree);
    assert!(tree.tick_animations(0.001));
    let before = position(&tree);
    assert!(before > earlier && before < 100.0);
    target(&mut tree, -20.0);
    assert_eq!(position(&tree), before);
    assert!(tree.tick_animations(0.001));
    let after = position(&tree);
    assert!(((after - before) / (before - earlier) - 1.0).abs() < 0.1);
    let _ = tree.tick_animations(4.0);
    assert_eq!(position(&tree), -20.0);
    assert!(!tree.has_active_animations());
}

#[test]
fn direct_paint_edits_update_the_underlying_value_without_interrupting_keyframes() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_animation(
        node,
        Some(Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, UiValue::F64(0.25)), (1.0, UiValue::F64(0.75))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }),
    );
    assert_eq!(tree.style(node).unwrap().opacity, 0.25);
    tree.node_mut(node).unwrap().set_opacity(0.9).unwrap();
    assert_eq!(tree.style(node).unwrap().opacity, 0.25);
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.style(node).unwrap().opacity, 0.9);
}

#[test]
fn removing_a_trapping_scope_can_restore_focus_outside_it() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 40.0));
    let first = child(&mut tree, panel, Rect::new(10.0, 10.0, 10.0, 10.0));
    let next = child(&mut tree, root, Rect::new(45.0, 0.0, 10.0, 10.0));
    tree.set_focus_scope(
        panel,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    tree.set_focus(Some(first));
    tree.set_focus_recovery(first, FocusRecovery { target: Some(next) });
    let _ = tree.remove_subtree(panel);
    assert_eq!(tree.focused(), Some(next));
}

#[test]
fn a_scroll_view_reveals_unclipped_overflow_from_nested_layout_children() {
    use fret_core::PointerId;
    use fret_core::layout::{EdgeInsets, LayoutPass, Length, Position, ViewportMetrics};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let wrapper = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
        }),
    );
    tree.append_child(root, wrapper).unwrap();
    let first = child(&mut tree, wrapper, Rect::default());
    let last = child(&mut tree, wrapper, Rect::default());
    for (node, top) in [(first, 0.0), (last, 150.0)] {
        tree.node_mut(node)
            .and_then(|mut node| {
                node.set_style(NodeStyle::default().with(|style| {
                    style.width = Length::Px(10.0);
                    style.height = Length::Px(10.0);
                    style.position = Position::Absolute;
                    style.inset = EdgeInsets {
                        top: Length::Px(top),
                        ..Default::default()
                    };
                    style.focus_mode = fret_core::FocusMode::All;
                }))
            })
            .unwrap();
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    tree.set_focus(Some(first));
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(last));
    assert_eq!(tree.scroll_offset(root), [0.0, 60.0]);
    assert_eq!(tree.hit_test(root, [5.0, 95.0]), Some(last));
    let _ = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [f32::NAN, f32::NEG_INFINITY],
            modifiers: Default::default(),
            point: [5.0, 95.0],
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 60.0]);
    let _ = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, -100.0],
            modifiers: Default::default(),
            point: [5.0, 95.0],
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
}

#[test]
fn dropping_a_transition_keeps_the_authored_transform() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    let spec = TransitionSpec {
        duration: 0.5,
        curve: Curve::Linear,
    };
    tree.set_transitions(node, &[(MotionProperty::TranslateX, spec)]);
    let _ = tree
        .node_mut(node)
        .is_ok_and(|mut node| node.apply_property("translate-x", &UiValue::F64(20.0)));
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.transform(node).unwrap().translate[0], 10.0);
    tree.set_transitions(node, &[]);
    assert_eq!(tree.transform(node).unwrap().translate[0], 20.0);
    assert!(!tree.tick_animations(0.25));
}

#[test]
fn non_trapping_scopes_apply_local_tab_order_and_allow_exit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, panel).unwrap();
    let a = child(&mut tree, panel, Rect::new(0.0, 0.0, 10.0, 10.0));
    let b = child(&mut tree, panel, Rect::new(15.0, 0.0, 10.0, 10.0));
    let next = child(&mut tree, root, Rect::new(30.0, 0.0, 10.0, 10.0));
    tree.set_focus_scope(
        panel,
        Some(FocusScope {
            trap: false,
            tab_order: vec![b, a],
            ..Default::default()
        }),
    );
    tree.set_focus(Some(b));
    let tab = InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Tab,
            modifiers: Modifiers::default(),
        },
        repeat: false,
    };
    let _ = tree.dispatch(root, tab.clone(), Default::default());
    assert_eq!(tree.focused(), Some(a));
    let _ = tree.dispatch(root, tab, Default::default());
    assert_eq!(tree.focused(), Some(next));
    tree.set_focus(Some(b));
    navigate(&mut tree, root, NavDirection::Right);
    assert_eq!(tree.focused(), Some(next));
}

#[test]
fn removing_ancestor_of_layer_restores_return_focus_and_modal_respects_inner_trap() {
    use fret_core::behaviors::{Layer, LayerKind};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let opener = child(&mut tree, root, Rect::new(60.0, 0.0, 10.0, 10.0));
    let owner = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, owner).unwrap();
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(owner, menu).unwrap();
    child(&mut tree, menu, Rect::new(0.0, 0.0, 10.0, 10.0));
    tree.set_focus(Some(opener));
    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
        }),
    )
    .unwrap();
    let _ = tree.remove_subtree(owner);
    assert_eq!(tree.focused(), Some(opener));
    let popover = tree.spawn(NodeKind::Box, NodeStyle::default());
    let option = child(&mut tree, popover, Rect::new(0.0, 0.0, 10.0, 10.0));
    tree.open_layer(
        root,
        Layer::new(popover, LayerKind::Popover).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
        }),
    )
    .unwrap();
    tree.set_focus(Some(option));
    let _ = tree.remove_subtree(popover);
    assert_eq!(tree.focused(), Some(opener));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let inner = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(modal, inner).unwrap();
    let a = child(&mut tree, inner, Rect::new(0.0, 0.0, 10.0, 10.0));
    let b = child(&mut tree, modal, Rect::new(20.0, 0.0, 10.0, 10.0));
    tree.set_focus_scope(
        inner,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(a));
    tree.set_focus(Some(b));
    navigate(&mut tree, root, NavDirection::Right);
    assert_eq!(tree.focused(), Some(a));
}

#[test]
fn escape_dismisses_a_layer_with_a_synchronous_exit() {
    use std::sync::Arc;

    use fret_core::{
        ActionId, ChangeSource, EventKind, UiAction,
        behaviors::{Layer, LayerKind},
    };

    for (delay, reduced) in [(0.0, true), (-0.1, false)] {
        let mut tree = UiTree::new();
        tree.set_reduced_motion(reduced);
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let trigger = child(&mut tree, surface, Rect::new(0.0, 0.0, 20.0, 20.0));
        let layer = tree.spawn(NodeKind::Box, NodeStyle::default());
        let option = child(&mut tree, layer, Rect::new(0.0, 24.0, 20.0, 20.0));
        let end = ActionId(1);
        tree.set_event_actions(layer, &[(EventKind::AnimationEnd, end)]);
        tree.set_exit_animation(
            layer,
            Some(Arc::new(Animation {
                duration: 0.1,
                delay,
                tracks: vec![
                    KeyframeTrack::new(
                        MotionProperty::Opacity,
                        vec![(0.0, UiValue::F64(1.0)), (1.0, UiValue::F64(0.0))],
                    )
                    .unwrap(),
                ],
                ..Default::default()
            })),
        );
        assert!(tree.set_focus_in(surface, trigger));
        tree.open_layer(
            surface,
            Layer::new(layer, LayerKind::Popover).with(|layer| {
                layer.dismiss_on_escape = true;
                layer.initial_focus = Some(option);
            }),
        )
        .unwrap();
        assert_eq!(tree.focused(), Some(option));
        assert!(
            tree.dispatch(
                surface,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                    repeat: false,
                },
                Default::default()
            )
            .consumed
        );
        assert!(!tree.layers().contains(layer));
        assert_eq!(tree.focused(), Some(trigger));
        assert!(!tree.pseudo_state(layer).contains(PseudoState::EXITING));
        assert_eq!(tree.style(layer).unwrap().opacity, 1.0);
        let _ = tree.tick_animations(1.0);
        assert!(matches!(tree.pending_actions(), [UiAction::Trigger {
            source: node, action, source_kind: ChangeSource::Keyboard, ..
        }] if *node == layer && *action == end));
    }
}

#[test]
fn motion_clamps_retargets_applies_initial_frame_and_snaps_reduced_spatial_tracks() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.0;
        }),
    );
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0)))
        .unwrap();
    tree.set_transitions(
        root,
        &[(
            MotionProperty::Opacity,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    let _ = tree
        .node_mut(root)
        .is_ok_and(|mut node| node.apply_property("opacity", &UiValue::F64(4.0)));
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.style(root).unwrap().opacity, 0.25);
    tree.set_animation(
        root,
        Some(Animation {
            duration: 2.0,
            fill: AnimationFill::Forwards,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::TranslateX,
                    vec![(0.0, UiValue::F64(10.0)), (1.0, UiValue::F64(60.0))],
                )
                .unwrap(),
            ],
            ..Animation::default()
        }),
    );
    assert_eq!(tree.visual_bounds(root).unwrap().x, 10.0);
    let _ = tree.tick_animations(1.0);
    assert_eq!(tree.hit_test(root, [40.0, 5.0]), Some(root));
    tree.set_reduced_motion(true);
    assert_eq!(tree.visual_bounds(root).unwrap().x, 60.0);
}

#[test]
fn partial_style_edits_leave_motion_targets_and_keyframe_bases_intact() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_transitions(
        node,
        &[(
            MotionProperty::Opacity,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    tree.node_mut(node).unwrap().set_opacity(0.0).unwrap();
    tree.node_mut(node)
        .unwrap()
        .edit_style(|style| style.flex_grow = 1.0)
        .unwrap();
    let _ = tree.tick_animations(0.25);
    assert_eq!(tree.style(node).unwrap().opacity, 0.75);

    tree.set_transitions(node, &[]);
    tree.set_animation(
        node,
        Some(Animation {
            duration: 1.0,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, UiValue::F64(0.5)), (1.0, UiValue::F64(0.9))],
                )
                .unwrap(),
            ],
            ..Default::default()
        }),
    );
    let sample = tree.style(node).unwrap();
    assert_eq!(sample.opacity, 0.5);
    tree.node_mut(node)
        .unwrap()
        .edit_style(|style| style.flex_grow = 2.0)
        .unwrap();
    let _ = tree.tick_animations(1.0);
    assert_eq!(tree.style(node).unwrap().opacity, 0.0);

    tree.set_animation(
        node,
        Some(Animation {
            duration: 1.0,
            tracks: vec![
                KeyframeTrack::new(MotionProperty::Opacity, vec![(0.0, UiValue::F64(0.5))])
                    .unwrap(),
            ],
            ..Default::default()
        }),
    );
    tree.node_mut(node).unwrap().set_style(sample).unwrap();
    let _ = tree.tick_animations(1.0);
    assert_eq!(tree.style(node).unwrap().opacity, 0.5);
}

#[test]
fn geometry_behaviors_have_finite_results_for_invalid_inputs() {
    use fret_core::behaviors::SpatialNav;
    let bounds = Rect::new(0.0, 0.0, 10.0, 10.0);
    let invalid = Rect::new(f32::NAN, 0.0, 10.0, 10.0);
    assert!(SpatialNav::score(bounds, invalid, NavDirection::Right).is_none());
    let (placed, _) = compute_placement(
        bounds,
        [1.0, f32::NAN],
        invalid,
        Placement {
            gap: f32::NAN,
            ..Default::default()
        },
    );
    assert!(
        [placed.x, placed.y, placed.width, placed.height]
            .into_iter()
            .all(f32::is_finite)
    );
    for curve in [
        Curve::Linear,
        Curve::CubicBezier(0.2, f32::NAN, 0.7, 1.0),
        Curve::Spring {
            response: f32::NAN,
            damping: f32::INFINITY,
        },
    ] {
        assert!(curve.sample(f32::NAN).is_finite());
        assert!(curve.sample(0.5).is_finite());
    }
}

#[test]
fn scroll_ignores_non_finite_axes_without_discarding_the_other_axis() {
    use fret_core::PointerId;
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(20.0);
            style.height = Length::Px(20.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let overflow = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(100.0);
            style.flex_shrink = 0.0;
        }),
    );
    tree.append_child(root, overflow).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([20.0, 20.0])));
    for (delta, expected) in [
        ([f32::NAN, 5.0], [0.0, 5.0]),
        ([7.0, f32::INFINITY], [7.0, 5.0]),
    ] {
        let _ = tree.dispatch(
            root,
            InputEvent::Wheel {
                id: PointerId::Mouse,
                delta,
                modifiers: Default::default(),
                point: [5.0, 5.0],
            },
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(root), expected);
    }
}

#[test]
fn resetting_anchors_restores_saved_focus_or_focuses_the_exposed_modal() {
    use fret_core::behaviors::{Layer, LayerKind};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let opener = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let anchor = child(&mut tree, root, Rect::new(25.0, 0.0, 20.0, 20.0));
    let layer = |id, kind, anchor| {
        Layer::new(id, kind).with(|layer| {
            layer.anchor = anchor;
        })
    };
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    let item = child(&mut tree, popup, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_focus(Some(opener));
    tree.open_layer(root, layer(popup, LayerKind::Popover, Some(anchor)))
        .unwrap();
    tree.set_focus(Some(item));
    tree.reset_interactive_subtrees([anchor]);
    assert!(!tree.layers().contains(popup));
    assert_eq!(tree.focused(), Some(opener));

    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = child(&mut tree, modal, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.open_layer(root, layer(modal, LayerKind::Modal, None))
        .unwrap();
    assert_eq!(tree.focused(), Some(first));
    tree.set_focus(None);
    let empty_modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, layer(empty_modal, LayerKind::Modal, Some(anchor)))
        .unwrap();
    assert_eq!(tree.focused(), Some(empty_modal));
    tree.reset_interactive_subtrees([anchor]);
    assert!(!tree.layers().contains(empty_modal));
    assert_eq!(tree.focused(), Some(first));
}

#[test]
fn spatial_navigation_skips_clipped_sibling_rows_and_reveals_in_nested_scrollers() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let from = child(&mut tree, root, Rect::new(0.0, 0.0, 10.0, 10.0));
    let scroll_style = NodeStyle::default().with(|style| {
        (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
    });
    let sibling = tree.spawn(NodeKind::Box, scroll_style.clone());
    tree.append_child(root, sibling).unwrap();
    tree.node_mut(sibling)
        .and_then(|mut node| node.set_bounds(Rect::new(15.0, 0.0, 10.0, 20.0)))
        .unwrap();
    let offscreen = child(&mut tree, sibling, Rect::new(26.0, 0.0, 10.0, 10.0));
    let visible = child(&mut tree, root, Rect::new(70.0, 0.0, 10.0, 10.0));
    tree.set_focus(Some(from));
    navigate(&mut tree, root, NavDirection::Right);
    assert_eq!(tree.focused(), Some(visible));
    assert!(!tree.pseudo_state(offscreen).contains(PseudoState::FOCUSED));

    let outer = tree.spawn(NodeKind::Box, scroll_style.clone());
    let inner = tree.spawn(NodeKind::Box, scroll_style);
    tree.append_child(root, outer).unwrap();
    tree.append_child(outer, inner).unwrap();
    tree.node_mut(outer)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 50.0, 40.0)))
        .unwrap();
    tree.node_mut(inner)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 60.0, 50.0, 30.0)))
        .unwrap();
    let current = child(&mut tree, inner, Rect::new(0.0, 65.0, 20.0, 10.0));
    let next = child(&mut tree, inner, Rect::new(0.0, 110.0, 20.0, 10.0));
    tree.set_focus(Some(current));
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(next));
    assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
    assert_eq!(tree.scroll_offset(outer), [0.0, 50.0]);
    assert_eq!(tree.visual_bounds(next).unwrap().y, 30.0);
}

#[test]
fn non_filling_shadow_animation_and_transition_to_none_remove_phantom_shadow_entries() {
    use fret_render::{BoxShadow, Color, QuadDecoration};

    let inset = BoxShadow {
        offset: [0.0, 1.0],
        blur: 0.0,
        spread: 0.0,
        color: Color::WHITE,
        inset: true,
    };
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            let mut decoration = QuadDecoration::default();
            decoration.shadows.push(inset);
            style.decoration = Some(decoration);
        }),
    );
    tree.set_animation(
        node,
        Some(Animation {
            duration: 1.0,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::ShadowOffsetY,
                    vec![(0.0, UiValue::F64(4.0)), (1.0, UiValue::F64(12.0))],
                )
                .unwrap(),
            ],
            ..Default::default()
        }),
    );
    assert_eq!(
        tree.style(node).unwrap().decoration.unwrap().shadows.len(),
        2
    );
    let _ = tree.tick_animations(0.5);
    let mid = tree.style(node).unwrap().decoration.unwrap();
    assert_eq!(mid.shadows.len(), 2);
    assert_eq!(mid.shadows[1].offset[1], 8.0);
    let _ = tree.tick_animations(0.5);
    let restored = tree.style(node).unwrap().decoration.unwrap();
    assert_eq!(restored.shadows.as_slice(), &[inset]);

    // Clearing a shadowed node to `box-shadow: none` with a shadow transition drops the entry on settle.
    let plain = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(
        tree.node_mut(plain)
            .unwrap()
            .apply_property("box-shadow", &UiValue::Str("0 6px 8px #00000080".into()))
    );
    tree.set_transitions(
        plain,
        &[(
            MotionProperty::ShadowOffsetY,
            TransitionSpec {
                duration: 1.0,
                curve: Curve::Linear,
            },
        )],
    );
    assert!(
        tree.node_mut(plain)
            .unwrap()
            .apply_property("box-shadow", &UiValue::Str("none".into()))
    );
    let _ = tree.tick_animations(0.5);
    assert_eq!(
        tree.style(plain).unwrap().decoration.unwrap().shadows[0].offset[1],
        3.0
    );
    let _ = tree.tick_animations(0.5);
    assert!(tree.style(plain).unwrap().decoration.is_none());
}
