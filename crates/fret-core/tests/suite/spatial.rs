use fret_core::{
    ActionId, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PointerFilter,
    Transform2d, UiTree,
    behaviors::{Layer, LayerKind, Placement},
    layout::{LayoutPass, Length, ViewportMetrics},
};
use fret_render::{Corners, Rect};

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
    })
}

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 120.0])));
}

#[test]
fn collapsed_popover_projects_forward_and_honors_an_explicit_center() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, fixed(160.0, 120.0));
    let anchor = tree
        .spawn_child(root, NodeKind::Box, fixed(32.0, 20.0))
        .unwrap();
    let popup = tree.spawn(NodeKind::Box, fixed(60.0, 40.0));
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(anchor);
            layer.placement = Some(Placement::default());
        }),
    )
    .unwrap();
    tree.set_transform_origin_explicit(popup, true).unwrap();
    tree.node_mut(popup)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                scale: [0.0; 2],
                ..Default::default()
            })
        })
        .unwrap();
    layout(&mut tree);
    assert_eq!(
        tree.local_bounds(popup),
        Some(Rect::new(0.0, 0.0, 60.0, 40.0))
    );
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(30.0, 40.0, 0.0, 0.0))
    );
    assert_eq!(tree.layout_point(popup, [30.0, 40.0]), None);

    tree.node_mut(popup)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                scale: [0.5; 2],
                ..Default::default()
            })
        })
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(15.0, 30.0, 30.0, 20.0))
    );
    assert_eq!(tree.hit_test(root, [30.0, 40.0]), Some(popup));

    tree.node_mut(popup)
        .and_then(|mut node| node.set_transform(Transform2d::default()))
        .unwrap();
    tree.reconcile_pointer_hover(root);
    assert_eq!(
        tree.visual_bounds(popup),
        Some(Rect::new(0.0, 20.0, 60.0, 40.0))
    );
}

#[test]
fn rounded_child_clip_rejects_hits_in_its_transformed_cutaway() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, fixed(160.0, 120.0));
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(40.0, 40.0).with(|style| {
                style.clip_children = true;
                style.pointer_filter = PointerFilter::IgnoreSelf;
                style.corners = Corners::all(20.0);
            }),
        )
        .unwrap();
    let button = tree
        .spawn_child(panel, NodeKind::Box, fixed(40.0, 40.0))
        .unwrap();
    tree.set_click_action(button, Some(ActionId(7)));
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [12.0, 7.0],
                rotation: std::f32::consts::FRAC_PI_4,
                ..Default::default()
            })
        })
        .unwrap();
    layout(&mut tree);
    let world = tree.world_affine(panel).unwrap();
    let [x, y] = world.point([2.0, 2.0]);
    assert_ne!(tree.hit_test(root, [x, y]), Some(button));
    let [x, y] = world.point([20.0, 20.0]);
    assert_eq!(tree.hit_test(root, [x, y]), Some(button));
}

#[test]
fn deep_hit_and_tab_walk_on_a_small_native_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, NodeStyle::default());
            let mut parent: NodeId = root;
            for _ in 0..8_000 {
                parent = tree
                    .spawn_child(parent, NodeKind::Box, NodeStyle::default())
                    .unwrap();
            }
            let leaf = tree
                .spawn_child(
                    parent,
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.focus_mode = fret_core::FocusMode::All;
                    }),
                )
                .unwrap();
            tree.node_mut(leaf)
                .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 24.0, 24.0)))
                .unwrap();
            assert_eq!(tree.hit_test(root, [4.0, 4.0]), Some(leaf));
            let _ = tree.dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
                    repeat: false,
                },
                Default::default(),
            );
            assert_eq!(tree.focused(), Some(leaf));
        })
        .unwrap()
        .join()
        .unwrap();
}
