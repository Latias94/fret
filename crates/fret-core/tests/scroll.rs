use fret_core::input::PointerPhase;
use fret_core::layout::{
    Length, Overflow, OverscrollBehavior, Position, Size, ViewportMetrics, layout_tree,
};
use fret_core::{
    InputEvent, Modifiers, NodeId, NodeKind, NodeStyle, PointerButton, PointerEvents, PointerId,
    UiTree,
};
use fret_core::{paint::extract_draw_list, text::TextLayoutCache};
use fret_render::{Color, DrawCmd, DrawList};

fn layout(tree: &mut UiTree) {
    layout_tree(
        tree,
        ViewportMetrics::new((200.0, 200.0)),
        |_, _, _, _, _| Size::ZERO,
    );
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

    tree.set_style(content, box_size(110.0, 120.0)).unwrap();
    layout(&mut tree);
    assert_eq!(tree.scroll_offset(root), [10.0, 70.0]);
    tree.style_mut(root, |style| style.height = Length::Px(140.0))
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
        tree.dispatch_input(root, wheel([0.0, 25.0], false))
            .consumed
    );
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert!(tree.dispatch_input(root, wheel([0.0, 25.0], true)).consumed);
    assert_eq!(tree.scroll_offset(inner), [25.0, 50.0]);
    tree.style_mut(inner, |style| {
        style.overscroll_behavior = OverscrollBehavior::Auto
    })
    .unwrap();
    assert!(tree.set_scroll_offset(inner, [25.0, 40.0]));
    assert!(
        tree.dispatch_input(root, wheel([0.0, 25.0], false))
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
            style.pointer_events = PointerEvents::BoxNone;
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
    assert_eq!(tree.hit_test(root, 10.0, 60.0), Some(child));
    assert_eq!(tree.hit_test(root, 105.0, 50.0), None);
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut TextLayoutCache::new(), 1.0, &mut list);
    assert!(list.commands().iter().any(|command| {
        matches!(command, DrawCmd::PushClip(clip) if clip.contains(10.0, 60.0) && !clip.contains(105.0, 60.0))
    }));
}

fn swipe(tree: &mut UiTree, root: NodeId, points: &[f32]) {
    let id = PointerId::Touch(1);
    let button = PointerButton::Primary;
    let start = points[0];
    assert!(
        tree.dispatch_input(root, PointerPhase::Down(button).at(id, [8.0, start]))
            .consumed
    );
    for pair in points.windows(2) {
        let _ = tree.tick_caret(0.016);
        let _ = tree.dispatch_input(
            root,
            PointerPhase::Move([0.0, pair[1] - pair[0]]).at(id, [8.0, pair[1]]),
        );
    }
    let _ = tree.dispatch_input(
        root,
        PointerPhase::Up(button).at(id, [8.0, *points.last().unwrap()]),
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
    assert!(tree.apply_property(min, "width", &Length::Px(30.0).into()));
    assert!(tree.apply_property(min, "min-width", &Length::Rem(2.5).into()));
    assert!(tree.apply_property(min, "min-height", &Length::Px(18.0).into()));
    let max = tree.spawn(NodeKind::Box, box_size(180.0, 20.0));
    assert!(tree.apply_property(max, "max-width", &Length::Vw(50.0).into()));
    let ratio = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(tree.apply_property(ratio, "width", &Length::Px(180.0).into()));
    assert!(tree.apply_property(ratio, "aspect-ratio", &2.0.into()));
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
    let response = tree.dispatch_input(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            x: 5.0,
            y: 5.0,
            delta: [0.0, 10.0],
            modifiers: Modifiers::default(),
        },
    );
    assert!(!response.consumed);
}
