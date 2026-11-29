use fret_core::EventKind;
use fret_core::input::{CaptureIntercept as C, CaptureRule, PointerPhase};
use fret_core::layout::{FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree};
use fret_core::{
    ActionId, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerEvents, PointerId, PseudoState, Transform2d, UiAction, UiTree,
};
use fret_render::{Corners, Rect};

fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(parent, id).unwrap();
    tree.set_bounds(id, bounds);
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
fn capture_runs_outer_first_then_intercepts_pointer_key_and_wheel_before_the_target() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let pane = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 40.0));
    let button = child(&mut tree, pane, Rect::new(0.0, 0.0, 25.0, 25.0));
    let sibling = child(&mut tree, root, Rect::new(70.0, 0.0, 20.0, 20.0));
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
    let press = tree.dispatch_input(root, PointerPhase::Down(primary).at(mouse, [5.0, 5.0]));
    assert!(press.consumed && press.target == Some(pane));
    assert_eq!(tree.focused(), Some(sibling));
    assert!(tree.pointer_capture(mouse).is_none());
    assert_eq!(
        actions(&mut tree),
        [(root, ActionId(1)), (pane, ActionId(2))]
    );
    assert!(
        tree.dispatch_input(root, PointerPhase::Up(primary).at(mouse, [5.0, 5.0]))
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
    for event in [key, PointerPhase::Wheel([0.0, 20.0]).at(mouse, [5.0, 5.0])] {
        let response = tree.dispatch_input(root, event);
        assert!(response.consumed && response.target == Some(pane));
        assert_eq!(
            actions(&mut tree),
            [(root, ActionId(1)), (pane, ActionId(2))]
        );
    }
    tree.set_capture_rules(pane, &[]);
    let _ = tree.dispatch_input(root, PointerPhase::Down(primary).at(mouse, [5.0, 5.0]));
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
            style.overflow = Overflow::Scroll;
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
    layout_tree(
        &mut tree,
        ViewportMetrics::new((50.0, 25.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    let primary = PointerButton::Primary;
    for (finger, travel) in [(1, 5.0), (2, 10.0)] {
        let touch = PointerId::Touch(finger);
        assert_eq!(
            tree.dispatch_input(root, PointerPhase::Down(primary).at(touch, [5.0, 20.0]))
                .target,
            Some(button)
        );
        let point = [5.0, 20.0 - travel];
        let moved = tree.dispatch_input(root, PointerPhase::Move([0.0, -travel]).at(touch, point));
        if travel > 8.0 {
            assert_eq!(moved.target, Some(root));
            assert_eq!(tree.scroll_offset(root), [0.0, travel]);
            assert!(!tree.pseudo_state(button).contains(PseudoState::ACTIVE));
            let _ = tree.dispatch_input(
                root,
                PointerPhase::Move([0.0, -3.0]).at(touch, [5.0, point[1] - 3.0]),
            );
            assert_eq!(tree.scroll_offset(root), [0.0, 13.0]);
        } else {
            assert_eq!(moved.target, Some(button));
            assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        }
        assert!(
            tree.dispatch_input(root, PointerPhase::Up(primary).at(touch, point))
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
fn rounded_hit_and_transformed_custom_shape_share_pointer_routing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_events = PointerEvents::BoxNone;
        }),
    );
    let circle = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.corners = Corners::all(50.0);
        }),
    );
    tree.append_child(root, circle).unwrap();
    tree.set_bounds(circle, Rect::new(20.0, 30.0, 100.0, 100.0));
    tree.set_click_action(circle, Some(ActionId(8)));
    assert_eq!(tree.hit_test(root, 21.0, 31.0), None);
    assert_eq!(tree.hit_test(root, 70.0, 31.0), Some(circle));
    assert_eq!(tree.hit_test(root, 70.0, 80.0), Some(circle));
    tree.set_transform(
        circle,
        Transform2d {
            translate: [10.0, 10.0],
            ..Default::default()
        },
    )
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
            .dispatch_input_with_hit_filter(
                root,
                PointerPhase::Down(primary).at(mouse, miss),
                Some(&ring)
            )
            .consumed
    );
    for phase in [PointerPhase::Down(primary), PointerPhase::Up(primary)] {
        assert_eq!(
            tree.dispatch_input_with_hit_filter(root, phase.at(mouse, hit), Some(&ring))
                .target,
            Some(circle)
        );
    }
    assert_eq!(actions(&mut tree), [(circle, ActionId(8))]);
    let exclude = |_, _| false;
    tree.reconcile_pointer_hover_with_hit_filter(root, Some(&exclude));
    assert!(!tree.pseudo_state(circle).contains(PseudoState::HOVERED));
}
