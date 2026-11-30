use fret_core::EventKind;
use fret_core::behaviors::{Curve, Layer, LayerKind, MotionProperty, TransitionSpec};
use fret_core::input::PointerPhase;
use fret_core::layout::{
    Display, FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree,
};
use fret_core::{
    ActionId, CursorIcon, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerEvents,
    PointerId, PseudoState, Transform2d, UiAction, UiTree,
};
use fret_render::Rect;

const MOUSE: PointerId = PointerId::Mouse;

fn hover(tree: &mut UiTree, root: NodeId, point: [f32; 2]) {
    let _ = tree.dispatch_input(root, PointerPhase::Move([12.0, 0.0]).at(MOUSE, point));
}

fn hovered(tree: &UiTree, id: NodeId) -> bool {
    tree.pseudo_state(id).contains(PseudoState::HOVERED)
}

fn layer(id: NodeId, kind: LayerKind) -> Layer {
    Layer::new(id, kind)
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
        tree.set_cursor(id, Some(cursor));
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
    layout_tree(
        &mut tree,
        ViewportMetrics::new((50.0, 20.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    hover(&mut tree, root, [5.0, 5.0]);
    assert_eq!(tree.cursor_icon(), CursorIcon::Grab);
    assert!(hovered(&tree, first));
    let scrolled = tree.dispatch_input(
        root,
        PointerPhase::Wheel([0.0, 20.0], Default::default()).at(MOUSE, [5.0, 5.0]),
    );
    assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    assert_eq!(scrolled.cursor, CursorIcon::Help);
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
    let solve = |tree: &mut UiTree| {
        layout_tree(
            tree,
            ViewportMetrics::new((100.0, 100.0)),
            |_, _, _, _, _| Size::ZERO,
        )
    };
    solve(&mut tree);
    hover(&mut tree, root, [5.0, 25.0]);
    assert!(hovered(&tree, second));
    style.height = Length::Px(30.0);
    tree.set_style(first, style).unwrap();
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
    tree.set_transform(
        first,
        Transform2d {
            translate: [60.0, 0.0],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tree.tick_animations(0.5));
    assert!(!hovered(&tree, first));
    tree.style_mut(first, |style| style.display = Display::None)
        .unwrap();
    solve(&mut tree);
    hover(&mut tree, root, [5.0, 5.0]);
    assert!(hovered(&tree, second));
    tree.set_pseudo_state(second, PseudoState::DISABLED, true);
    assert!(!hovered(&tree, second));
    tree.set_pseudo_state(second, PseudoState::DISABLED, false);
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    tree.style_mut(second, |style| style.pointer_events = PointerEvents::None)
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert!(!hovered(&tree, second));
    tree.style_mut(second, |style| style.pointer_events = PointerEvents::Auto)
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    tree.style_mut(second, |style| style.display = Display::None)
        .unwrap();
    assert!(!hovered(&tree, second));
    let _ = tree.dispatch_input(root, InputEvent::PointerLeave { id: MOUSE });
    tree.style_mut(second, |style| style.display = Display::Flex)
        .unwrap();
    solve(&mut tree);
    assert!(!hovered(&tree, root) && !hovered(&tree, second));
    assert_eq!(tree.cursor_icon(), CursorIcon::Default);
}

#[test]
fn passive_layer_preserves_its_trigger_and_closing_a_menu_unmasks_it() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trigger = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, trigger).unwrap();
    tree.set_bounds(trigger, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.set_event_actions(trigger, &[(EventKind::PointerLeave, ActionId(1))]);
    tree.set_cursor(trigger, Some(CursorIcon::Help));
    hover(&mut tree, root, [5.0, 5.0]);
    let tooltip = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_events = PointerEvents::None;
        }),
    );
    tree.set_bounds(tooltip, Rect::new(0.0, 0.0, 50.0, 30.0));
    tree.open_layer(
        root,
        layer(tooltip, LayerKind::Persistent).with(|layer| {
            layer.anchor = Some(trigger);
        }),
    )
    .unwrap();
    assert!(hovered(&tree, trigger));
    assert!(tree.pending_actions().is_empty());
    let _ = tree.dispatch_input(
        root,
        PointerPhase::Down(PointerButton::Primary).at(MOUSE, [5.0, 5.0]),
    );
    assert_eq!(tree.pointer_capture(MOUSE).unwrap().target, trigger);
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(menu, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.open_layer(root, layer(menu, LayerKind::Menu)).unwrap();
    assert!(hovered(&tree, menu));
    assert!(!hovered(&tree, trigger));
    assert!(tree.pointer_capture(MOUSE).is_none());
    let _ = tree.close_layer(menu);
    assert!(hovered(&tree, trigger));
    assert_eq!(tree.cursor_icon(), CursorIcon::Help);
    tree.set_click_action(trigger, Some(ActionId(2)));
    assert!(
        tree.dispatch_input(
            root,
            PointerPhase::Up(PointerButton::Primary).at(MOUSE, [5.0, 5.0])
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
    tree.set_bounds(first, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_bounds(second, Rect::new(20.0, 0.0, 20.0, 20.0));
    let primary = PointerButton::Primary;
    let _ = tree.dispatch_input(root, PointerPhase::Down(primary).at(MOUSE, [5.0, 5.0]));
    assert_eq!(tree.pointer_capture(MOUSE).unwrap().target, first);
    tree.set_transform(
        second,
        Transform2d {
            translate: [-20.0, 0.0],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tree.pointer_capture(MOUSE).is_some());
    tree.reconcile_pointer_hover(root);
    assert!(hovered(&tree, second));
    assert!(tree.pointer_capture(MOUSE).is_none());
    let _ = tree.dispatch_input(root, PointerPhase::Up(primary).at(MOUSE, [5.0, 5.0]));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn stationary_hover_stays_frozen_during_a_locked_explicit_capture() {
    use fret_core::{CursorIcon, PointerEvents, input::PointerCapture};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let control = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.pointer_events = PointerEvents::BoxNone;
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
        tree.set_bounds(id, Rect::new(0.0, 0.0, 20.0, 20.0));
    }
    tree.set_bounds(covering, Rect::new(20.0, 0.0, 20.0, 20.0));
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
    tree.set_transform(
        covering,
        Transform2d {
            translate: [-20.0, 0.0],
            ..Default::default()
        },
    )
    .unwrap();
    for _ in 0..2 {
        tree.reconcile_pointer_hover(root);
        assert_eq!(tree.pointer_capture(MOUSE), Some(capture));
        assert_eq!(tree.cursor_icon(), CursorIcon::Grabbing);
        assert!(hovered(&tree, control));
        assert!(!hovered(&tree, covering));
        assert!(tree.pending_actions().is_empty());
    }
    let _ = tree.dispatch_input(
        root,
        PointerPhase::Up(PointerButton::Primary).at(MOUSE, [5.0, 5.0]),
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
    tree.set_bounds(child, Rect::new(0.0, 0.0, 40.0, 40.0));
    tree.set_cursor(child, Some(CursorIcon::Grab));
    tree.set_event_actions(child, &[(EventKind::PointerEnter, ActionId(2))]);
    hover(&mut tree, root, [5.0; 2]);
    assert!(hovered(&tree, child));
    let _ = tree.take_actions();
    let _ = tree.dispatch_input(other, InputEvent::PointerCancel { id: MOUSE });
    assert!(hovered(&tree, child));
    assert_eq!(tree.cursor_icon(), CursorIcon::Grab);
    tree.set_pseudo_state(child, PseudoState::DISABLED, true);
    assert!(!hovered(&tree, child));
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.cursor_icon(), CursorIcon::NotAllowed);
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
    tree.set_bounds(first, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_bounds(second, Rect::new(25.0, 0.0, 20.0, 20.0));
    tree.set_event_actions(first, &[(EventKind::PointerLeave, ActionId(41))]);
    tree.set_event_actions(second, &[(EventKind::PointerEnter, ActionId(42))]);
    hover(&mut tree, root, [5.0, 5.0]);

    let cover = Transform2d {
        translate: [-25.0, 0.0],
        ..Default::default()
    };
    for _ in 0..32 {
        tree.set_transform(second, cover).unwrap();
        tree.set_transform(second, Transform2d::default()).unwrap();
    }
    assert!(tree.pending_actions().is_empty());
    assert!(hovered(&tree, first));
    tree.reconcile_pointer_hover(root);
    assert!(tree.pending_actions().is_empty());

    tree.set_transform(second, cover).unwrap();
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
