use fret_core::EventKind;
use fret_core::input::{CaptureIntercept as C, CaptureRule, PointerPhase};
use fret_core::layout::{
    Direction, EdgeInsets, FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, DirtyFlags, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerEvents, PointerId, PseudoState, Transform2d, UiAction, UiTree,
};
use fret_render::{Color, Corners, DrawList, Rect};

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
    for event in [
        key,
        PointerPhase::Wheel([0.0, 20.0], Default::default()).at(mouse, [5.0, 5.0]),
    ] {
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
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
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

#[test]
fn one_pixel_divider_has_a_six_pixel_hit_band_with_identical_layout_and_paint() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(50.0);
        }),
    );
    let divider = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(1.0);
                style.height = Length::Px(30.0);
                style.margin = EdgeInsets {
                    start: Length::Px(40.0),
                    ..EdgeInsets::ZERO
                };
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let viewport = ViewportMetrics::new((100.0, 50.0));
    let layout = |tree: &mut UiTree| layout_tree(tree, viewport, |_, _, _, _, _| Size::ZERO);
    layout(&mut tree);
    let bounds = tree.bounds(divider).unwrap();
    assert_eq!((bounds.x, bounds.width), (40.0, 1.0));
    let mut text = TextLayoutCache::new();
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let original = list.commands().to_vec();
    assert_eq!(original.len(), 1);
    let at = |phase: PointerPhase| phase.at(PointerId::Mouse, [38.0, 15.0]);
    let _ = tree.dispatch_input(root, at(PointerPhase::Move([0.0; 2])));
    assert!(!tree.pseudo_state(divider).contains(PseudoState::HOVERED));

    tree.clear_dirty();
    tree.style_mut(divider, |style| {
        style.hit_slop = EdgeInsets {
            start: Length::Px(2.5),
            end: Length::Px(2.5),
            ..EdgeInsets::ZERO
        };
    })
    .unwrap();
    assert!(tree.dirty_flags(divider).contains(DirtyFlags::HIT));
    assert!(!tree.dirty_flags(divider).contains(DirtyFlags::LAYOUT));
    assert!(!tree.pseudo_state(divider).contains(PseudoState::HOVERED));
    tree.reconcile_pointer_hover(root);
    assert!(tree.pseudo_state(divider).contains(PseudoState::HOVERED));
    for x in [37.5, 38.0, 40.5, 43.5] {
        assert_eq!(tree.hit_test(root, x, 15.0), Some(divider));
    }
    for x in [37.49, 43.51] {
        assert_eq!(tree.hit_test(root, x, 15.0), Some(root));
    }
    assert_ne!(tree.inspect_hit_test(root, [38.0, 15.0]), Some(divider));
    tree.set_click_action(divider, Some(ActionId(9)));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        assert_eq!(tree.dispatch_input(root, at(phase)).target, Some(divider));
    }
    assert_eq!(actions(&mut tree), [(divider, ActionId(9))]);
    layout(&mut tree);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(tree.bounds(divider), Some(bounds));
    assert_eq!(list.commands(), original);
}

#[test]
fn hit_slop_resolves_logical_units_and_stops_at_the_ancestor_clip() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Rtl, None);
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
            style.height = Length::Px(20.0);
            style.clip_children = true;
            style.pointer_events = PointerEvents::BoxNone;
        }),
    );
    let button = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(10.0);
                style.margin.start = Length::Px(5.0);
                style.hit_slop.start = Length::Rem(0.25);
            }),
        )
        .unwrap();
    let mut viewport = ViewportMetrics::new((40.0, 20.0));
    viewport.root_font_size = 8.0;
    layout_tree(&mut tree, viewport, |_, _, _, _, _| Size::ZERO);
    let bounds = tree.bounds(button).unwrap();
    assert_eq!(bounds, Rect::new(25.0, 0.0, 10.0, 20.0));
    assert_eq!(tree.hit_test(root, 24.0, 10.0), None);
    assert_eq!(tree.hit_test(root, 37.0, 10.0), Some(button));
    let _ = tree.dispatch_input(
        root,
        PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [39.0, 10.0]),
    );
    assert!(!tree.pseudo_state(button).contains(PseudoState::HOVERED));

    viewport.root_font_size = 32.0;
    layout_tree(&mut tree, viewport, |_, _, _, _, _| Size::ZERO);
    assert_eq!(tree.bounds(button), Some(bounds));
    assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    assert_eq!(tree.hit_test(root, 39.0, 10.0), Some(button));
    assert_eq!(tree.hit_test(root, 41.0, 10.0), None);
}

#[test]
fn entirely_clipped_out_item_cannot_steal_hits_with_slop() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let behind = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 20.0));
    let scroll = child(&mut tree, root, Rect::new(0.0, 0.0, 40.0, 20.0));
    tree.style_mut(scroll, |style| {
        (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        style.pointer_events = PointerEvents::BoxNone;
    })
    .unwrap();
    let row = child(&mut tree, scroll, Rect::new(42.0, 0.0, 10.0, 20.0));
    tree.style_mut(row, |style| style.hit_slop.start = Length::Px(10.0))
        .unwrap();
    assert_eq!(tree.hit_test(root, 39.0, 10.0), Some(behind));
    assert_eq!(tree.hit_test(root, 41.0, 10.0), Some(behind));

    tree.set_bounds(row, Rect::new(38.0, 0.0, 10.0, 20.0));
    assert_eq!(tree.hit_test(root, 33.0, 10.0), Some(row));
    assert_eq!(tree.hit_test(root, 41.0, 10.0), Some(behind));
}

#[test]
fn touch_scroll_respects_propagation_explicit_capture_and_the_editor() {
    for mode in ["stop", "capture", "editor"] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(25.0);
                (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let leaf = tree
            .spawn_child(
                root,
                NodeKind::Text("editor".into()),
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(100.0);
                    style.flex_shrink = 0.0;
                    style.stop_propagation = mode == "stop";
                    style.focusable = mode == "editor";
                }),
            )
            .unwrap();
        if mode == "editor" {
            tree.set_text_input(leaf, Some(Default::default()));
        }
        layout_tree(
            &mut tree,
            ViewportMetrics::new((80.0, 25.0)),
            |_, _, _, _, _| Size::ZERO,
        );
        let id = PointerId::Touch(7);
        let _ = tree.dispatch_input(
            root,
            PointerPhase::Down(PointerButton::Primary).at(id, [4.0, 21.0]),
        );
        if mode == "editor" {
            assert!(tree.is_text_editing(leaf));
        }
        if mode == "capture" {
            assert!(tree.capture_pointer(fret_core::input::PointerCapture {
                id,
                target: leaf,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: false,
            }));
        }
        let motion = tree.dispatch_input(root, PointerPhase::Move([0.0, -16.0]).at(id, [4.0, 5.0]));
        assert_eq!(motion.target, Some(leaf), "{mode}");
        assert_eq!(tree.scroll_offset(root), [0.0; 2], "{mode}");
        assert_eq!(tree.pointer_capture(id).unwrap().target, leaf);
    }
}
