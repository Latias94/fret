use fret_core::behaviors::{Layer, LayerKind, PlacementTarget};
use fret_core::input::PointerPhase;
use fret_core::layout::{LayoutPass, Length, Position, RootSizing, ViewportMetrics};
use fret_core::{ActionId, NodeKind, NodeStyle, PointerButton, PointerId, UiTree};
use fret_widgets::virtual_list::{NodePool, PoolChange};

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
    })
}

#[test]
fn recycled_row_dismisses_old_context_menu_before_rebinding() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, fixed(240.0, 180.0));
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, ['A'], |tree, change| {
        let PoolChange::Bind { node, .. } = change else {
            unreachable!()
        };
        tree.node_mut(node)
            .unwrap()
            .set_style(fixed(84.0, 24.0))
            .unwrap();
        tree.append_child(surface, node).unwrap();
    });
    let row = pool.get(&'A').unwrap();
    let trigger = tree
        .spawn_child(row, NodeKind::Box, fixed(84.0, 24.0))
        .unwrap();
    let menu = tree.spawn(NodeKind::Box, fixed(64.0, 34.0));
    let item = tree
        .spawn_child(menu, NodeKind::Box, fixed(64.0, 34.0))
        .unwrap();
    tree.set_click_action(item, Some(ActionId(1)));
    tree.open_layer(
        surface,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.anchor = Some(trigger);
            layer.hide_when_detached = true;
            layer.placement_target = Some(PlacementTarget::Point([100.0, 44.0]));
        }),
    )
    .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 180.0]))
                .for_root(surface, RootSizing::Surface),
        )
    };
    layout(&mut tree);
    let open_rect = tree.visual_bounds(trigger).unwrap();
    let before = tree.semantics_id(trigger);
    let point = [112.0, 56.0];
    assert_eq!(
        tree.dispatch(
            surface,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
            Default::default()
        )
        .target,
        Some(item)
    );

    pool.reconcile(&mut tree, ['B'], |tree, change| {
        assert!(matches!(
            change,
            PoolChange::Bind {
                previous: Some('A'),
                ..
            }
        ));
        assert_eq!(tree.visual_bounds(trigger), Some(open_rect));
        assert_ne!(tree.semantics_id(trigger), before);
        assert!(!tree.layers().contains(menu));
        tree.set_click_action(item, Some(ActionId(2)));
    });
    assert_eq!(pool.get(&'B'), Some(row));
    assert!(
        tree.dispatch(
            surface,
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
            Default::default()
        )
        .consumed
    );
    assert_ne!(tree.hit_test(surface, point), Some(item));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn menu_detaches_when_the_same_anchor_is_clipped_out() {
    use fret_core::layout::Overflow;

    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, fixed(200.0, 160.0));
    let scroller = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            fixed(96.0, 50.0).with(|style| style.overflow_y = Overflow::Scroll),
        )
        .unwrap();
    let row = tree
        .spawn_child(
            scroller,
            NodeKind::Box,
            fixed(96.0, 24.0).with(|style| {
                style.position = Position::Absolute;
                style.inset.top = Length::Px(10.0);
            }),
        )
        .unwrap();
    tree.spawn_child(
        scroller,
        NodeKind::Box,
        fixed(80.0, 200.0).with(|style| style.flex_shrink = 0.0),
    )
    .unwrap();
    let menu = tree.spawn(NodeKind::Box, fixed(112.0, 36.0));
    tree.open_layer(
        surface,
        Layer::new(menu, LayerKind::Menu).with(|layer| {
            layer.hide_when_detached = true;
            layer.placement_target = Some(PlacementTarget::Anchor(row));
        }),
    )
    .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([200.0, 160.0]))
            .for_root(surface, RootSizing::Surface),
    );
    let identity = tree.semantics_id(row);
    assert!(tree.layer_placement(menu).is_some());
    assert!(tree.set_scroll_offset(scroller, [0.0, 100.0]));
    tree.reconcile_pointer_hover(surface);
    assert!(!tree.layers().contains(menu));
    assert_eq!(tree.semantics_id(row), identity);
}
