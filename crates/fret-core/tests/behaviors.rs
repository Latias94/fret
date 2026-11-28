use fret_core::behaviors::{
    Animation, Curve, FocusCause, FocusRecovery, FocusScope, KeyframeTrack, MotionProperty,
    NavNeighbors, NavTarget, PlacementSide, RovingFocus, SelectionMode, SelectionModel,
    SpringSolver, TransitionSpec, compute_placement,
};
use fret_core::input::{KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{Display, Overflow};
use fret_core::{
    ActiveInputDevice, DirtyFlags, InputEvent, NavDirection, NodeId, NodeKind, NodeStyle,
    PseudoState, Transform2d, UiTree, UiValue,
};
use fret_render::{Color, Rect};

fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_bounds(id, bounds);
    tree.append_child(parent, id).unwrap();
    id
}

fn navigate(tree: &mut UiTree, root: NodeId, direction: NavDirection) {
    tree.dispatch_input(
        root,
        InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
        },
    );
}

#[test]
fn navigation_prefers_scrollers_and_obeys_links_scopes_and_focus_recovery() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let scope = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            overflow: Overflow::Scroll,
            ..Default::default()
        },
    );
    tree.append_child(root, scope).unwrap();
    tree.set_bounds(scope, Rect::new(0.0, 0.0, 20.0, 30.0));
    let first = child(&mut tree, scope, Rect::new(0.0, 0.0, 10.0, 10.0));
    let second = child(&mut tree, scope, Rect::new(0.0, 40.0, 10.0, 10.0));
    let third = child(&mut tree, scope, Rect::new(0.0, 60.0, 10.0, 10.0));
    let outside = child(&mut tree, root, Rect::new(0.0, 12.0, 10.0, 10.0));
    tree.set_focus(Some(first));
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(second));
    assert_eq!(tree.scroll_offset(scope), [0.0, 20.0]);
    assert_eq!(tree.hit_test(root, 5.0, 25.0), Some(second));
    tree.set_focus_scope(
        scope,
        FocusScope {
            trap: true,
            remember_last: true,
            tab_order: vec![first, second, third],
            ..Default::default()
        },
    );
    tree.set_focus(Some(outside));
    assert_eq!(tree.focused(), Some(second));

    tree.set_key(third, "third").unwrap();
    tree.set_nav_neighbors(
        second,
        NavNeighbors {
            down: NavTarget::Block,
            right: NavTarget::Key("third".into()),
            ..Default::default()
        },
    );
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(second));
    navigate(&mut tree, root, NavDirection::Right);
    assert_eq!(tree.focused(), Some(third));
    tree.dispatch_input(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Tab,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
    );
    assert_eq!(tree.focused(), Some(first));
    tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(third),
        },
    );
    tree.remove_subtree(first);
    assert_eq!(tree.focused(), Some(third));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    tree.apply_property(third, "display", &UiValue::Str("none".into()));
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
        PlacementSide::Below,
        5.0,
    );
    assert_eq!(
        (rect, side),
        (Rect::new(70.0, 60.0, 30.0, 20.0), PlacementSide::Above)
    );
    let rows = ["a", "b", "c"].map(fret_core::behaviors::RowKey::new);
    let mut selection = SelectionModel::new(SelectionMode::Multiple);
    selection.select(rows[2].clone(), &rows, false, false);
    selection.select(rows[0].clone(), &rows, true, false);
    for key in ["a", "b", "c"] {
        assert!(selection.contains(key));
    }
    selection.select(rows[1].clone(), &rows, false, true);
    assert!(!selection.contains("b"));
    assert_eq!(RovingFocus::step(&[1, 2, 3], Some(1), true, true), Some(3));
}

#[test]
fn animations_stay_in_paint_and_obey_reduced_motion() {
    for damping in [0.4, 1.0, 1.7] {
        assert!(SpringSolver::solve(0.0, 0.5, damping).abs() < 1e-6);
        assert!((SpringSolver::solve(5.0, 0.5, damping) - 1.0).abs() < 1e-4);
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
    tree.apply_property(node, "opacity", &UiValue::F64(0.0));
    tree.set_transform(
        node,
        Transform2d {
            translate: [12.0, 0.0],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tree.tick_animations(0.05));
    assert!((tree.style(node).unwrap().opacity - 0.9).abs() < 1e-6);
    assert!((tree.transform(node).unwrap().translate[0] - 1.2).abs() < 1e-6);
    tree.set_reduced_motion(true);
    assert_eq!(tree.transform(node).unwrap().translate[0], 12.0);
    assert!(tree.tick_animations(0.05));
    assert_eq!(tree.style(node).unwrap().opacity, 0.0);
    assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT | DirtyFlags::HIT);
    assert!(!tree.tick_animations(0.1));

    tree.set_animation(
        node,
        Some(Animation {
            duration: 0.25,
            curve: Curve::Linear,
            looping: true,
            essential: false,
            tracks: vec![KeyframeTrack {
                property: MotionProperty::Background,
                frames: vec![
                    (0.0, UiValue::Color(Color::BLACK)),
                    (1.0, UiValue::Color(Color::WHITE)),
                ],
            }],
        }),
    );
    tree.tick_animations(0.125);
    assert_eq!(tree.style(node).unwrap().background, Color::BLACK);
    assert!(!tree.tick_animations(0.125));
    tree.set_reduced_motion(false);
    assert!(tree.tick_animations(0.125));
    assert_eq!(
        tree.style(node).unwrap().background,
        Color::from_linear(0.5, 0.5, 0.5, 1.0)
    );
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
        FocusScope {
            trap: true,
            ..Default::default()
        },
    );
    tree.set_focus(Some(first));
    tree.set_focus_recovery(first, FocusRecovery { target: Some(next) });
    tree.remove_subtree(panel);
    assert_eq!(tree.focused(), Some(next));
}

#[test]
fn a_scroll_view_reveals_unclipped_overflow_from_nested_layout_children() {
    use fret_core::PointerId;
    use fret_core::layout::{EdgeInsets, Length, Position, Size, ViewportMetrics, layout_tree};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(100.0),
            height: Length::Px(100.0),
            overflow: Overflow::Scroll,
            ..Default::default()
        },
    );
    let wrapper = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(100.0),
            height: Length::Px(100.0),
            ..Default::default()
        },
    );
    tree.append_child(root, wrapper).unwrap();
    let first = child(&mut tree, wrapper, Rect::default());
    let last = child(&mut tree, wrapper, Rect::default());
    for (node, top) in [(first, 0.0), (last, 150.0)] {
        tree.set_style(
            node,
            NodeStyle {
                width: Length::Px(10.0),
                height: Length::Px(10.0),
                position: Position::Absolute,
                inset: EdgeInsets {
                    top: Length::Px(top),
                    ..Default::default()
                },
                focusable: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
    layout_tree(
        &mut tree,
        ViewportMetrics::new((100.0, 100.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    tree.set_focus(Some(first));
    navigate(&mut tree, root, NavDirection::Down);
    assert_eq!(tree.focused(), Some(last));
    assert_eq!(tree.scroll_offset(root), [0.0, 60.0]);
    assert_eq!(tree.hit_test(root, 5.0, 95.0), Some(last));
    tree.dispatch_input(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            x: 5.0,
            y: 95.0,
            delta: [0.0, -100.0],
        },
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
    tree.apply_property(node, "translate-x", &UiValue::F64(20.0));
    tree.tick_animations(0.25);
    assert_eq!(tree.transform(node).unwrap().translate[0], 10.0);
    tree.set_transitions(node, &[]);
    assert_eq!(tree.transform(node).unwrap().translate[0], 20.0);
    assert!(!tree.tick_animations(0.25));
}
