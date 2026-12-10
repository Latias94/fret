use fret_core::behaviors::{FocusCause, FocusRecovery, Layer, LayerKind};
use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::{
    ActiveInputDevice, InputEvent, NavDirection, NodeId, NodeKind, NodeStyle, SeatId, Transform2d,
    UiTree,
};
use fret_render::Rect;

fn scroll_style() -> NodeStyle {
    NodeStyle::default()
        .with(|style| (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll))
}

#[test]
fn focus_reveal_preserves_the_orthogonal_scroll_writer() {
    for moving in 0..2 {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            scroll_style().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(100.0);
            }),
        );
        let content = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(300.0);
                    style.height = Length::Px(300.0);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
        let [x, y] = std::array::from_fn(|axis| if axis == moving { 120.0 } else { 40.0 });
        let target = tree
            .spawn_child(
                content,
                NodeKind::Box,
                focus_style().with(|style| {
                    style.position = fret_core::layout::Position::Absolute;
                    style.inset.left = Some(Length::Px(x));
                    style.inset.top = Length::Px(y);
                    style.width = Length::Px(10.0);
                    style.height = Length::Px(10.0);
                }),
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
        assert_eq!(tree.scroll_limit(root), [200.0; 2]);
        let orthogonal = 1 - moving;
        let kept = tree
            .acquire_scroll_write_lease(root, root, orthogonal as u8)
            .unwrap();
        let revoked = tree
            .acquire_scroll_write_lease(root, root, moving as u8)
            .unwrap();

        assert!(tree.set_focus_in(root, target));
        assert_eq!(tree.scroll_offset(root)[moving], 30.0);
        assert!(!tree.write_leased_scroll(revoked, 50.0));
        assert!(tree.write_leased_scroll(kept, 20.0));
        assert_eq!(tree.scroll_offset(root)[orthogonal], 20.0);
    }
}

#[test]
fn focus_reveal_respects_scroll_padding_and_target_margin() {
    use fret_core::UiValue;

    let mut tree = UiTree::new();
    let root = boxed(
        &mut tree,
        None,
        scroll_style(),
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    let top = boxed(
        &mut tree,
        Some(root),
        focus_style(),
        Rect::new(0.0, 45.0, 20.0, 10.0),
    );
    let bottom = boxed(
        &mut tree,
        Some(root),
        focus_style(),
        Rect::new(0.0, 115.0, 20.0, 10.0),
    );
    let mut viewport = tree.node_mut(root).unwrap();
    assert!(viewport.apply_property("scroll-padding-top", &UiValue::F64(16.0)));
    assert!(viewport.apply_property("scroll-padding-bottom", &UiValue::F64(12.0)));
    for (id, property) in [(top, "scroll-margin-top"), (bottom, "scroll-margin-bottom")] {
        assert!(
            tree.node_mut(id)
                .unwrap()
                .apply_property(property, &UiValue::F64(4.0))
        );
    }
    assert!(tree.set_focus_in(root, bottom));
    assert_eq!(tree.scroll_offset(root)[1], 41.0);
    assert_eq!(tree.visual_bounds(bottom).unwrap().y, 74.0);
    assert!(tree.set_focus_in(root, top));
    assert_eq!(tree.scroll_offset(root)[1], 25.0);
    assert_eq!(tree.visual_bounds(top).unwrap().y, 20.0);
}

fn focus_style() -> NodeStyle {
    NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All)
}

fn boxed(tree: &mut UiTree, parent: Option<NodeId>, style: NodeStyle, bounds: Rect) -> NodeId {
    let node = tree.spawn(NodeKind::Box, style);
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    node
}

#[test]
fn focus_ring_insets_at_a_rounded_scroll_edge_and_recovers_inside_the_scrollport() {
    use fret_core::{
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Color, Corners, DrawCmd, DrawList, QuadDecoration};

    let mut tree = UiTree::new();
    let frame = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(160.0);
            style.height = Length::Px(100.0);
        }),
    );
    let root = tree
        .spawn_child(
            frame,
            NodeKind::Box,
            scroll_style().with(|style| {
                style.position = fret_core::layout::Position::Absolute;
                style.inset.left = Some(Length::Px(21.0));
                style.inset.top = Length::Px(17.0);
                style.width = Length::Px(80.0);
                style.height = Length::Px(48.0);
                style.corners = Corners::all(12.0);
            }),
        )
        .unwrap();
    let target = tree
        .spawn_child(
            root,
            NodeKind::Box,
            focus_style().with(|style| {
                style.position = fret_core::layout::Position::Absolute;
                style.inset.left = Some(Length::Px(4.0));
                style.inset.top = Length::Px(48.0);
                style.width = Length::Px(24.0);
                style.height = Length::Px(12.0);
                style.decoration = Some(QuadDecoration {
                    ring_width: 2.0,
                    ring_offset: 1.0,
                    ring_color: Color::WHITE,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
    tree.spawn_child(
        root,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.position = fret_core::layout::Position::Absolute;
            style.inset.left = Some(Length::Px(0.0));
            style.inset.top = Length::Px(163.0);
            style.width = Length::Px(8.0);
            style.height = Length::Px(8.0);
        }),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 100.0])));
    assert!(tree.navigate_focus_for_seat(frame, SeatId::PRIMARY, target));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut ring = |tree: &UiTree| {
        extract_draw_list(tree, frame, &mut text, &mut paint, 1.0, &mut list);
        list.commands()
            .iter()
            .find_map(|command| match *command {
                DrawCmd::SdfQuad {
                    paint: Some(quad), ..
                } => list.decoration(list.quad_paint(quad)?.decoration?),
                _ => None,
            })
            .map(|ring| (ring.ring_offset, ring.ring_width))
            .unwrap()
    };

    assert!(tree.set_scroll_offset(root, [0.0, 48.0]));
    assert_eq!(tree.visual_bounds(target).unwrap().y, 17.0);
    let (offset, width) = ring(&tree);
    assert_eq!(width, 2.0);
    assert_eq!((offset + width).round(), -2.0);

    assert!(tree.set_scroll_offset(root, [0.0, 24.0]));
    assert_eq!(tree.visual_bounds(target).unwrap().y, 41.0);
    assert_eq!(ring(&tree), (1.0, 2.0));
}

#[test]
fn programmatic_focus_reveals_through_transformed_scrollers_up_to_the_surface_root() {
    let mut tree = UiTree::new();
    let outside = boxed(
        &mut tree,
        None,
        scroll_style(),
        Rect::new(0.0, 0.0, 20.0, 20.0),
    );
    let root = boxed(
        &mut tree,
        Some(outside),
        scroll_style(),
        Rect::new(0.0, 0.0, 100.0, 40.0),
    );
    let inner = boxed(
        &mut tree,
        Some(root),
        scroll_style(),
        Rect::new(30.0, 60.0, 50.0, 30.0),
    );
    let item = boxed(
        &mut tree,
        Some(inner),
        focus_style(),
        Rect::new(90.0, 105.0, 20.0, 10.0),
    );
    tree.node_mut(inner)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [0.0, 10.0],
                scale: [2.0; 2],
                origin: [0.0; 2],
                ..Default::default()
            })
        })
        .unwrap();
    tree.node_mut(item)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [5.0; 2],
                ..Default::default()
            })
        })
        .unwrap();

    assert_ne!(tree.hit_test(root, [80.0, 30.0]), Some(item));
    assert!(tree.set_focus_in(root, item));
    assert_eq!(tree.focused(), Some(item));
    assert_eq!(tree.scroll_offset(inner), [35.0, 30.0]);
    assert_eq!(tree.scroll_offset(root), [30.0, 90.0]);
    assert_eq!(tree.scroll_offset(outside), [0.0; 2]);
    assert_eq!(
        tree.visual_bounds(item),
        Some(Rect::new(60.0, 20.0, 40.0, 20.0))
    );
    assert_eq!(tree.hit_test(root, [80.0, 30.0]), Some(item));
}

#[test]
fn restored_focus_reveals_an_offscreen_recovery_target() {
    let mut tree = UiTree::new();
    let root = boxed(
        &mut tree,
        None,
        scroll_style(),
        Rect::new(0.0, 0.0, 50.0, 40.0),
    );
    let first = boxed(
        &mut tree,
        Some(root),
        focus_style(),
        Rect::new(0.0, 0.0, 10.0, 10.0),
    );
    let target = boxed(
        &mut tree,
        Some(root),
        focus_style(),
        Rect::new(0.0, 90.0, 10.0, 10.0),
    );
    tree.set_focus(Some(first));
    tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(target),
        },
    );

    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert!(tree.remove_subtree(first));
    assert_eq!(tree.focused(), Some(target));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    assert_eq!(tree.scroll_offset(root), [0.0, 60.0]);
    assert_eq!(tree.hit_test(root, [5.0, 35.0]), Some(target));
}

#[test]
fn opening_a_menu_reveals_its_initial_focus_inside_the_layer() {
    let mut tree = UiTree::new();
    let root = boxed(
        &mut tree,
        None,
        NodeStyle::default(),
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    let background = boxed(
        &mut tree,
        Some(root),
        scroll_style(),
        Rect::new(0.0, 0.0, 50.0, 20.0),
    );
    let anchor = boxed(
        &mut tree,
        Some(background),
        focus_style(),
        Rect::new(0.0, 0.0, 10.0, 10.0),
    );
    let menu = boxed(
        &mut tree,
        Some(anchor),
        scroll_style(),
        Rect::new(0.0, 35.0, 50.0, 30.0),
    );
    let item = boxed(
        &mut tree,
        Some(menu),
        focus_style(),
        Rect::new(0.0, 85.0, 10.0, 10.0),
    );
    tree.set_focus(Some(anchor));

    tree.open_layer(
        root,
        Layer::new(menu, LayerKind::Menu).with(|layer| layer.anchor = Some(anchor)),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(item));
    assert_eq!(tree.scroll_offset(menu), [0.0, 30.0]);
    assert_eq!(tree.scroll_offset(background), [0.0; 2]);
    assert_eq!(tree.hit_test(root, [5.0, 60.0]), Some(item));
}

#[test]
fn gamepad_focus_for_another_seat_reveals_a_clipped_item() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        scroll_style().with(|style| {
            style.width = Length::Px(30.0);
            style.height = Length::Px(30.0);
            style.flex_direction = FlexDirection::Column;
            style.gap = Length::Px(50.0);
        }),
    );
    let item = focus_style().with(|style| {
        style.width = Length::Px(10.0);
        style.height = Length::Px(10.0);
        style.flex_shrink = 0.0;
    });
    let first = tree.spawn_child(root, NodeKind::Box, item.clone()).unwrap();
    let target = tree.spawn_child(root, NodeKind::Box, item).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([30.0, 30.0])));

    let seat = SeatId(1);
    assert!(tree.set_focus_for_seat(root, seat, first));
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    let response = tree.dispatch(
        root,
        InputEvent::Navigate {
            seat,
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(target));
    assert_eq!(tree.focused(), None);
    assert_eq!(tree.scroll_offset(root), [0.0, 40.0]);
    assert_eq!(tree.hit_test(root, [5.0, 25.0]), Some(target));
}
