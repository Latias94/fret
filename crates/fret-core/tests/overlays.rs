use fret_core::EventKind;
use fret_core::behaviors::{
    Layer, LayerKind, Placement, PlacementAdjustments as Fit, PlacementAlign, PlacementSide,
    Tooltip, compute_placement,
};
use fret_core::input::PointerPhase;
use fret_core::layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerId, PseudoState, SeatId, Transform2d, UiAction, UiTree,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

const MOUSE: PointerId = PointerId::Mouse;
const PRIMARY: PointerButton = PointerButton::Primary;

fn layer(root: NodeId, kind: LayerKind) -> Layer {
    Layer::new(root, kind)
}

fn boxed(tree: &mut UiTree, parent: Option<NodeId>, rect: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focusable = true;
        }),
    );
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(rect))
        .unwrap();
    if let Some(parent) = parent {
        tree.append_child(parent, id).unwrap();
    }
    id
}

fn send(
    tree: &mut UiTree,
    root: NodeId,
    phase: PointerPhase,
    point: [f32; 2],
) -> fret_core::InputResponse {
    tree.dispatch(root, phase.at(MOUSE, point), Default::default())
}

fn actions(tree: &mut UiTree) -> Vec<ActionId> {
    tree.drain_actions()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            other => panic!("unexpected action {other:?}"),
        })
        .collect()
}

#[test]
fn parked_popup_does_not_reserve_inline_space_before_or_after_opening() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let mut spawn = |height| {
        tree.spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(height);
            }),
        )
        .unwrap()
    };
    let anchor = spawn(20.0);
    let popup = spawn(90.0);
    let after = spawn(10.0);
    let layout = |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
    tree.park_layer(popup).unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    assert!(tree.close_layer(popup));
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 20.0);
    tree.unregister_layer(popup);
    layout(&mut tree);
    assert_eq!(tree.bounds(after).unwrap().y, 110.0);
}

#[test]
fn unavailable_surface_layers_neither_paint_nor_handle_input() {
    use fret_core::{
        layout::Display,
        semantics::{SemanticsFlags as F, SemanticsNode},
    };

    for (display, flags) in [
        (Display::None, F::empty()),
        (Display::Flex, F::HIDDEN),
        (Display::Flex, F::DISABLED),
    ] {
        let mut tree = UiTree::new();
        let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
        let popup = boxed(&mut tree, None, Rect::new(30.0, 30.0, 40.0, 40.0));
        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = display))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|node| node.flags = flags),
                ))
            })
            .unwrap();
        tree.node_mut(popup)
            .and_then(|mut node| node.edit_style(|style| style.background = Color::WHITE))
            .unwrap();
        tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
        tree.open_layer(
            root,
            layer(popup, LayerKind::Modal).with(|layer| {
                layer.dismiss_on_escape = true;
                layer.dismiss_on_backdrop = true;
                layer.dismiss_on_blur = true;
                layer.block_shortcuts = true;
            }),
        )
        .unwrap();

        assert!(
            tree.semantic_flags(popup)
                .intersects(F::HIDDEN | F::DISABLED)
        );
        assert_ne!(tree.inspect_hit_test(root, [40.0, 40.0]), Some(popup));
        assert_eq!(tree.hit_test(root, [40.0, 40.0]), None);
        assert!(!send(&mut tree, root, PointerPhase::Down(PRIMARY), [5.0, 5.0]).consumed);
        assert!(!tree.wants_keyboard(root));
        assert!(
            !tree
                .dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                        repeat: false,
                    },
                    Default::default()
                )
                .consumed
        );
        assert!(
            !tree
                .dispatch(root, InputEvent::WindowFocus(false), Default::default())
                .consumed
        );
        assert!(tree.layers().contains(popup));
        assert!(tree.pending_actions().is_empty());

        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::new();
        let mut draw = DrawList::new();
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut draw);
        assert!(draw.commands().is_empty());
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| node.edit_style(|style| style.display = Display::Flex))
            .unwrap();
        extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut draw);
        assert!(matches!(draw.commands(), [DrawCmd::SdfQuad { .. }]));
        assert_eq!(tree.hit_test(root, [40.0, 40.0]), Some(popup));
    }
}

#[test]
fn closing_a_non_blocking_layer_cascades_through_descendants_and_restores_focus() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 140.0));
    let outside = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 10.0, 10.0));
    let outer = boxed(&mut tree, None, Rect::new(10.0, 10.0, 40.0, 40.0));
    let anchor = boxed(&mut tree, Some(outer), Rect::new(10.0, 10.0, 20.0, 20.0));
    let child = boxed(&mut tree, None, Rect::new(35.0, 35.0, 40.0, 40.0));
    let surface = boxed(&mut tree, Some(outer), Rect::new(15.0, 15.0, 20.0, 20.0));
    let persistent = boxed(&mut tree, Some(outer), Rect::new(60.0, 60.0, 20.0, 20.0));
    let nested = boxed(&mut tree, None, Rect::new(70.0, 70.0, 20.0, 20.0));
    assert!(tree.set_focus_in(root, outside));
    tree.open_layer(root, layer(outer, LayerKind::Popover))
        .unwrap();
    assert!(tree.set_focus_in(root, anchor));
    tree.open_layer(
        root,
        layer(child, LayerKind::Modal).with(|layer| layer.anchor = Some(anchor)),
    )
    .unwrap();
    tree.open_layer(root, layer(persistent, LayerKind::Persistent))
        .unwrap();
    tree.open_layer(surface, layer(nested, LayerKind::Persistent))
        .unwrap();
    assert_eq!(tree.focused(), Some(child));

    assert!(tree.close_layer(outer));
    assert!(tree.layers().paint_order().next().is_none());
    assert_eq!(tree.focused(), Some(outside));
}

#[test]
fn nested_surface_modals_restore_each_seat_in_both_close_orders() {
    const SECONDARY: SeatId = SeatId(1);
    for close_inner_first in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let panel = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let viewport = tree
            .spawn_child(panel, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let button = |tree: &mut UiTree, parent| {
            tree.spawn_child(
                parent,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focusable = true),
            )
            .unwrap()
        };
        let root_trigger = button(&mut tree, root);
        let viewport_trigger = button(&mut tree, viewport);
        let inner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let inner_item = button(&mut tree, inner);
        let outer = tree.spawn(NodeKind::Box, NodeStyle::default());
        let outer_item = button(&mut tree, outer);
        assert!(tree.set_focus_in(viewport, viewport_trigger));
        assert!(tree.set_focus_for_seat(root, SECONDARY, root_trigger));

        tree.open_layer(panel, layer(inner, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(inner_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
        tree.open_layer(root, layer(outer, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(outer_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(outer_item));

        if close_inner_first {
            assert!(tree.close_layer(inner));
            assert_eq!(tree.focused(), Some(outer_item));
            assert_eq!(tree.focused_for_seat(SECONDARY), Some(outer_item));
        }
        assert!(tree.close_layer(outer));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
        if !close_inner_first {
            assert_eq!(tree.layer_surface(inner), Some(panel));
            assert_eq!(tree.focused(), Some(inner_item));
            assert!(tree.close_layer(inner));
        }
        assert_eq!(tree.focused(), Some(viewport_trigger));

        // A modal opened on the viewport must recognize its restored seat.
        tree.open_layer(viewport, layer(inner, LayerKind::Modal))
            .unwrap();
        assert_eq!(tree.focused(), Some(inner_item));
        assert_eq!(tree.focused_for_seat(SECONDARY), Some(root_trigger));
    }
}

#[test]
fn clicking_a_popover_can_take_focus_from_a_non_modal_trap() {
    use fret_core::behaviors::FocusScope;

    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 140.0));
    let trap = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 30.0, 30.0));
    let inside = boxed(&mut tree, Some(trap), Rect::new(0.0, 0.0, 20.0, 20.0));
    let popup = boxed(&mut tree, None, Rect::new(35.0, 35.0, 40.0, 40.0));
    tree.set_focus_scope(
        trap,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_in(root, inside));
    tree.open_layer(root, layer(popup, LayerKind::Popover))
        .unwrap();
    assert_eq!(tree.focused(), Some(inside));
    assert_eq!(
        send(&mut tree, root, PointerPhase::Down(PRIMARY), [40.0, 40.0]).target,
        Some(popup)
    );
    assert_eq!(tree.focused(), Some(popup));
}

#[test]
fn cascading_menu_routes_to_ancestors_and_closes_the_entire_group_in_one_press() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 240.0, 180.0));
    let trigger = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 10.0, 10.0));
    let parent = boxed(&mut tree, None, Rect::new(0.0, 20.0, 45.0, 80.0));
    let anchor1 = boxed(&mut tree, Some(parent), Rect::new(5.0, 30.0, 30.0, 20.0));
    let other = boxed(&mut tree, Some(parent), Rect::new(5.0, 65.0, 30.0, 20.0));
    let middle = boxed(&mut tree, None, Rect::new(55.0, 35.0, 45.0, 80.0));
    let anchor2 = boxed(&mut tree, Some(middle), Rect::new(60.0, 45.0, 30.0, 20.0));
    let last = boxed(&mut tree, None, Rect::new(110.0, 60.0, 45.0, 80.0));
    tree.set_click_action(other, Some(ActionId(9)));
    tree.set_focus(Some(trigger));
    for (index, (popup, anchor, parent_layer)) in [
        (parent, trigger, None),
        (middle, anchor1, Some(parent)),
        (last, anchor2, Some(middle)),
    ]
    .into_iter()
    .enumerate()
    {
        tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(index as u32 + 1))]);
        tree.open_layer(
            root,
            layer(popup, LayerKind::Menu).with(|layer| {
                layer.anchor = Some(anchor);
                layer.parent_layer = parent_layer;
                layer.dismiss_on_escape = true;
                layer.dismiss_on_backdrop = true;
                layer.dismiss_on_blur = true;
            }),
        )
        .unwrap();
    }
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([12.0, 0.0]),
            [75.0, 55.0]
        )
        .target,
        Some(anchor2)
    );
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([30.0, 18.0]),
            [105.0, 73.0]
        )
        .target,
        Some(anchor2)
    );
    assert!(tree.pseudo_state(anchor2).contains(PseudoState::HOVERED));
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([14.0, 0.0]),
            [119.0, 73.0]
        )
        .target,
        Some(last)
    );
    assert_eq!(
        send(
            &mut tree,
            root,
            PointerPhase::Move([-100.0, 0.0]),
            [19.0, 73.0]
        )
        .target,
        Some(other)
    );
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [19.0, 73.0]).target,
            Some(other)
        );
    }
    assert_eq!(actions(&mut tree), [ActionId(9)]);
    assert!(send(&mut tree, root, PointerPhase::Down(PRIMARY), [200.0, 150.0]).consumed);
    assert_eq!(tree.layers().paint_order().count(), 0);
    assert_eq!(actions(&mut tree), [ActionId(3), ActionId(2), ActionId(1)]);
    assert_eq!(tree.focused(), Some(trigger));
}

#[test]
fn popovers_allow_background_clicks_and_click_through_dismiss_activates_in_one_click() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 160.0, 90.0));
    let button = boxed(&mut tree, Some(root), Rect::new(90.0, 0.0, 40.0, 40.0));
    let popup = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 50.0));
    tree.set_click_action(button, Some(ActionId(2)));
    tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
    tree.open_layer(root, layer(popup, LayerKind::Popover))
        .unwrap();
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [100.0, 10.0]).target,
            Some(button)
        );
    }
    assert!(tree.layers().contains(popup));
    assert_eq!(actions(&mut tree), [ActionId(2)]);
    let _ = tree.close_layer(popup);
    tree.open_layer(
        root,
        layer(popup, LayerKind::Menu).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_blur = true;
            layer.click_through_dismiss = true;
        }),
    )
    .unwrap();
    for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
        assert_eq!(
            send(&mut tree, root, phase, [100.0, 10.0]).target,
            Some(button)
        );
    }
    assert!(!tree.layers().contains(popup));
    assert_eq!(actions(&mut tree), [ActionId(1), ActionId(2)]);
}

#[test]
fn wheel_outside_and_window_blur_dismiss_light_layers() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 100.0, 100.0));
    let popup = boxed(&mut tree, None, Rect::new(0.0, 0.0, 40.0, 40.0));
    let persistent = boxed(&mut tree, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    tree.set_event_actions(popup, &[(EventKind::Dismiss, ActionId(1))]);
    tree.open_layer(root, layer(persistent, LayerKind::Persistent))
        .unwrap();
    let menu = layer(popup, LayerKind::Menu).with(|layer| {
        layer.dismiss_on_escape = true;
        layer.dismiss_on_backdrop = true;
        layer.dismiss_on_blur = true;
    });
    tree.open_layer(root, menu).unwrap();
    assert!(
        send(
            &mut tree,
            root,
            PointerPhase::Wheel([0.0, 5.0], Default::default()),
            [80.0, 70.0]
        )
        .consumed
    );
    assert!(!tree.layers().contains(popup));
    tree.open_layer(root, menu).unwrap();
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.layers().contains(popup) && tree.layers().contains(persistent));
    assert_eq!(actions(&mut tree), [ActionId(1), ActionId(1)]);
}

#[test]
fn positioned_popover_uses_measured_content_and_follows_scroll_transform_and_resize() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
            style.height = Length::Vh(100.0);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let scroller = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(100.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
            style.flex_shrink = 0.0;
        }),
    );
    let anchor = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(25.0);
            style.height = Length::Px(15.0);
            style.flex_shrink = 0.0;
        }),
    );
    let filler = |tree: &mut UiTree, height| {
        tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(height);
                style.flex_shrink = 0.0;
            }),
        )
    };
    let before = filler(&mut tree, 35.0);
    let after = filler(&mut tree, 130.0);
    tree.append_child(root, scroller).unwrap();
    for id in [before, anchor, after] {
        tree.append_child(scroller, id).unwrap();
    }
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.background = Color::WHITE;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    tree.append_child(anchor, popup).unwrap();
    let first = filler(&mut tree, 12.0);
    let second = filler(&mut tree, 22.0);
    tree.append_child(popup, first).unwrap();
    tree.append_child(popup, second).unwrap();
    tree.open_layer(
        root,
        layer(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement {
                gap: 5.0,
                ..Default::default()
            });
        }),
    )
    .unwrap();
    let solve =
        |tree: &mut UiTree, w, h| tree.layout(LayoutPass::new(ViewportMetrics::new([w, h])));
    solve(&mut tree, 140.0, 120.0);
    assert_eq!(tree.parent(popup), Some(anchor));
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(0.0, 55.0, 50.0, 34.0))
    );
    assert_eq!(tree.hit_test(root, [5.0, 58.0]), Some(first));
    let response = send(
        &mut tree,
        root,
        PointerPhase::Wheel([0.0, 20.0], Default::default()),
        [65.0, 80.0],
    );
    assert!(response.consumed);
    assert_eq!(tree.visual_bounds(popup).unwrap().y, 35.0);
    tree.node_mut(anchor)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [18.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.visual_bounds(popup).unwrap().x, 18.0);
    assert_eq!(tree.hit_test(root, [22.0, 38.0]), Some(first));
    assert_ne!(tree.hit_test(root, [5.0, 58.0]), Some(first));
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let [
        DrawCmd::PushTransform(matrix),
        DrawCmd::SdfQuad { bounds, .. },
        DrawCmd::PopTransform,
    ] = list.commands().last_chunk::<3>().unwrap()
    else {
        panic!(
            "expected positioned popup draw commands: {:?}",
            list.commands()
        );
    };
    let matrix = list.transform(*matrix).unwrap();
    assert_eq!(
        (bounds.x + matrix[3][0], bounds.y + matrix[3][1]),
        (18.0, 35.0)
    );
    solve(&mut tree, 45.0, 120.0);
    assert_eq!(
        tree.visual_bounds(popup).unwrap(),
        Rect::new(0.0, 35.0, 45.0, 34.0)
    );
    solve(&mut tree, 140.0, 120.0);
    assert_eq!(tree.visual_bounds(popup).unwrap().width, 50.0);
}

#[test]
fn placement_can_flip_both_axes_and_fit_with_a_margin_and_cross_alignment() {
    let area = Rect::new(-100.0, 15.0, 100.0, 80.0);
    let anchor = Rect::new(-20.0, 70.0, 10.0, 10.0);
    let fit = Placement {
        side: PlacementSide::Right,
        margin: 5.0,
        gap: 2.0,
        ..Default::default()
    };
    assert_eq!(
        compute_placement(anchor, [20.0, 30.0], area, fit),
        (Rect::new(-42.0, 50.0, 20.0, 30.0), PlacementSide::Left)
    );
    let centered = Placement {
        align: PlacementAlign::Center,
        adjustments: Fit::SLIDE_X | Fit::SLIDE_Y | Fit::RESIZE_X | Fit::RESIZE_Y,
        ..fit
    };
    let (rect, side) = compute_placement(anchor, [180.0, 120.0], area, centered);
    assert_eq!(side, PlacementSide::Right);
    assert_eq!(rect, Rect::new(-95.0, 20.0, 90.0, 70.0));
    let aligned = Placement {
        side: PlacementSide::Below,
        align: PlacementAlign::End,
        adjustments: Fit::empty(),
        ..fit
    };
    assert_eq!(
        compute_placement(anchor, [20.0, 10.0], area, aligned).0,
        Rect::new(-30.0, 82.0, 20.0, 10.0)
    );
}

#[test]
fn tooltip_waits_through_jitter_transfers_warm_and_cancels_without_stealing_hover() {
    let mut tree = UiTree::new();
    let root = boxed(&mut tree, None, Rect::new(0.0, 0.0, 120.0, 90.0));
    let a = boxed(&mut tree, Some(root), Rect::new(0.0, 0.0, 45.0, 22.0));
    let b = boxed(&mut tree, Some(root), Rect::new(45.0, 0.0, 50.0, 22.0));
    let popup_a = boxed(&mut tree, None, Rect::new(0.0, 0.0, 45.0, 20.0));
    let popup_b = boxed(&mut tree, None, Rect::new(0.0, 0.0, 50.0, 20.0));
    tree.set_tooltip(a, Some(Tooltip::new(popup_a))).unwrap();
    tree.set_tooltip(b, Some(Tooltip::new(popup_b))).unwrap();
    assert!(!tree.has_active_animations());
    let mv = PointerPhase::Move([12.0, 0.0]);
    let hovered = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::HOVERED);
    send(&mut tree, root, mv, [5.0, 5.0]);
    assert!(!tree.tick_tooltips(root, 0.3));
    send(&mut tree, root, mv, [11.0, 5.0]);
    assert!(!tree.tick_tooltips(root, 0.3));
    send(&mut tree, root, mv, [13.0, 5.0]);
    assert!(tree.tick_tooltips(root, 0.16));
    assert!(hovered(&tree, a) && tree.layers().contains(popup_a));
    assert_eq!(tree.hit_test(root, [6.0, 36.0]), Some(root));
    send(&mut tree, root, mv, [55.0, 5.0]);
    assert!(hovered(&tree, b) && tree.layers().contains(popup_b));
    assert!(!tree.layers().contains(popup_a));
    for cancel in [
        PointerPhase::Down(PRIMARY).at(MOUSE, [55.0, 5.0]),
        PointerPhase::Wheel([0.0, 5.0], Default::default()).at(MOUSE, [62.0, 5.0]),
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
            repeat: false,
        },
    ] {
        assert!(tree.layers().contains(popup_b));
        let _ = tree.dispatch(root, cancel, Default::default());
        assert!(!tree.layers().contains(popup_b));
        assert!(!tree.tick_tooltips(root, 1.0));
        send(&mut tree, root, PointerPhase::Up(PRIMARY), [55.0, 5.0]);
        send(&mut tree, root, mv, [75.0, 5.0]);
        assert!(tree.tick_tooltips(root, 0.5));
    }
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: MOUSE },
        Default::default(),
    );
    assert!(!tree.layers().contains(popup_b));
}
