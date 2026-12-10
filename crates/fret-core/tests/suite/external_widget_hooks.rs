use std::cell::Cell;

use fret_core::input::PointerPhase;
use fret_core::layout::{Display, FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics};
use fret_core::paint::{
    PaintCache, PaintOverlay, PaintOverlayContext, extract_draw_list,
    extract_draw_list_with_overlay,
};
use fret_core::text::TextLayoutCache;
use fret_core::{
    CursorIcon, DirtyFlags, DispatchOptions, InputEvent, NodeId, NodeKind, NodeStyle,
    PointerFilter, PointerId, PseudoState, Transform2d, UiTree,
};
use fret_render::{Color, DrawCmd, DrawList, MaterialId, Rect};

#[test]
fn external_frame_requests_coalesce_and_schedule_one_paint() {
    let mut tree = UiTree::new();
    let first = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = tree.spawn(NodeKind::Box, NodeStyle::default());
    let retired = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.clear_dirty();
    tree.request_anim_frame(first);
    tree.request_anim_frame(first);
    tree.request_anim_frame(second);
    assert!(!tree.has_dirty_visuals());
    assert!(!tree.has_active_animations());
    tree.request_anim_frame(retired);
    assert!(tree.remove_subtree(retired));
    assert!(!tree.tick_animations(0.016));
    tree.clear_dirty();

    assert!(tree.has_anim_frame_request());
    assert!(tree.take_anim_frame_request());
    assert!(tree.has_dirty_visuals());
    assert_eq!(tree.dirty_nodes().len(), 2);
    for node in [first, second] {
        assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT);
    }
    assert!(!tree.has_anim_frame_request());
    assert!(!tree.take_anim_frame_request());
    tree.clear_dirty();

    tree.request_anim_frame(retired);
    tree.request_anim_frame(second);
    assert!(tree.remove_subtree(second));
    assert!(!tree.take_anim_frame_request());
}

#[test]
fn dynamic_cursor_uses_filtered_hit_coordinates_with_scroll_and_transform() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(90.0);
            style.flex_direction = FlexDirection::Column;
            style.overflow_y = Overflow::Scroll;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    let widget = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(40.0);
                style.height = Length::Px(50.0);
                style.flex_shrink = 0.0;
                style.cursor = Some(CursorIcon::NotAllowed);
            }),
        )
        .unwrap();
    tree.spawn_child(
        root,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.height = Length::Px(150.0);
            style.flex_shrink = 0.0;
            style.pointer_filter = PointerFilter::IgnoreTree;
        }),
    )
    .unwrap();
    tree.node_mut(widget)
        .unwrap()
        .set_cursor(Some(CursorIcon::Grab))
        .unwrap();
    tree.node_mut(widget)
        .unwrap()
        .set_transform(Transform2d {
            translate: [10.0, 7.0],
            scale: [2.0, 2.0],
            origin: [0.0; 2],
            ..Default::default()
        })
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 90.0])));
    assert!(tree.set_scroll_offset(root, [0.0, 15.0]));
    let world = tree.world_affine(widget).unwrap();
    let hit_local = Cell::new(None);
    let cursor_local = Cell::new(None);
    let hit_filter = |node, local: [f32; 2]| {
        assert_eq!(node, widget);
        hit_local.set(Some(local));
        local[0] < 36.0
    };
    let resolver = |node, local: [f32; 2]| {
        assert_eq!(node, widget);
        cursor_local.set(Some(local));
        (local[0] < 10.0).then_some(CursorIcon::EwResize)
    };
    let pointer = PointerId::Mouse;
    for (local, target, cursor) in [
        ([2.0, 12.0], Some(widget), CursorIcon::EwResize),
        ([30.0, 16.0], Some(widget), CursorIcon::Grab),
        ([38.0, 18.0], None, CursorIcon::Default),
    ] {
        cursor_local.set(None);
        let response = tree.dispatch(
            root,
            PointerPhase::Move([20.0, 0.0]).at(pointer, world.point(local)),
            DispatchOptions {
                hit_filter: Some(&hit_filter),
                ..Default::default()
            },
        );
        assert_eq!(response.target, target);
        assert_eq!(hit_local.get(), Some(local));
        assert_eq!(tree.cursor_icon_with(pointer, Some(&resolver)), cursor);
        assert_eq!(cursor_local.get(), target.map(|_| local));
    }
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([20.0, 0.0]).at(pointer, world.point([2.0, 12.0])),
        Default::default(),
    );
    tree.set_pseudo_state(widget, PseudoState::DISABLED, true);
    assert_eq!(
        tree.cursor_icon_with(pointer, Some(&|_, _| panic!("disabled resolver"))),
        CursorIcon::NotAllowed
    );
    let _ = tree.dispatch(
        root,
        InputEvent::PointerLeave { id: pointer },
        Default::default(),
    );
    assert_eq!(
        tree.cursor_icon_with(pointer, Some(&|_, _| panic!("departed pointer"))),
        CursorIcon::Default
    );
}

struct Overlay {
    nodes: [NodeId; 2],
    painted: Vec<PaintOverlayContext>,
}

impl PaintOverlay for Overlay {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        self.nodes.contains(&node).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        self.painted.push(context);
        out.push_material(context.bounds, MaterialId(99), &[7], context.opacity, 4);
    }
}

fn set_bounds(tree: &mut UiTree, node: NodeId, bounds: Rect) {
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
}

#[test]
fn overlay_paints_after_inline_children_inside_the_node_transform_and_group() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.clip_children = true),
    );
    let group = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.clip_children = true;
                style.opacity = 0.5;
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(group, NodeKind::custom(MaterialId(1)), NodeStyle::default())
        .unwrap();
    let hidden = tree
        .spawn_child(
            group,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.display = Display::None),
        )
        .unwrap();
    let sibling = tree
        .spawn_child(root, NodeKind::custom(MaterialId(2)), NodeStyle::default())
        .unwrap();
    let face = Rect::new(20.0, 20.0, 50.0, 40.0);
    for (node, bounds) in [
        (root, Rect::new(0.0, 0.0, 180.0, 180.0)),
        (group, face),
        (child, Rect::new(22.0, 24.0, 20.0, 12.0)),
        (hidden, face),
        (sibling, Rect::new(110.0, 20.0, 20.0, 20.0)),
    ] {
        set_bounds(&mut tree, node, bounds);
    }
    tree.node_mut(group)
        .unwrap()
        .set_transform(Transform2d {
            translate: [3.0, 4.0],
            ..Default::default()
        })
        .unwrap();
    let mut overlay = Overlay {
        nodes: [group, hidden],
        painted: Vec::new(),
    };
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    extract_draw_list_with_overlay(
        &tree,
        root,
        &mut text,
        &mut cache,
        1.0,
        &mut list,
        &mut overlay,
    );
    assert!(list.is_balanced());
    assert!(
        matches!(overlay.painted.as_slice(), [context] if context.node == group && context.bounds == face && context.opacity == 1.0)
    );
    assert!(matches!(list.commands(), [
        DrawCmd::PushClip(_),
        DrawCmd::PushTransform(_),
        DrawCmd::PushLayer { opacity: 0.5, .. },
        DrawCmd::SdfQuad { .. },
        DrawCmd::PushClip(_),
        DrawCmd::CustomMaterial { material: MaterialId(1), .. },
        DrawCmd::PopClip,
        DrawCmd::CustomMaterial { material: MaterialId(99), payload, opacity: 1.0, .. },
        DrawCmd::PopLayer,
        DrawCmd::PopTransform,
        DrawCmd::CustomMaterial { material: MaterialId(2), .. },
        DrawCmd::PopClip,
    ] if list.material_payload(*payload) == Some(&[7])));

    extract_draw_list(&tree, root, &mut text, &mut cache, 1.0, &mut list);
    assert!(list.is_balanced());
    assert!(list.commands().iter().all(|cmd| !matches!(
        cmd,
        DrawCmd::CustomMaterial {
            material: MaterialId(99),
            ..
        }
    )));
}

#[test]
fn descendant_overlay_footprint_participates_in_ancestor_opacity() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.opacity = 0.5),
    );
    let leaf = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let sibling = tree
        .spawn_child(root, NodeKind::custom(MaterialId(2)), NodeStyle::default())
        .unwrap();
    let bounds = Rect::new(0.0, 0.0, 80.0, 80.0);
    for node in [root, leaf, sibling] {
        set_bounds(&mut tree, node, bounds);
    }
    let mut overlay = Overlay {
        nodes: [leaf, NodeId::default()],
        painted: Vec::new(),
    };
    let mut list = DrawList::new();
    extract_draw_list_with_overlay(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
        &mut overlay,
    );
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushLayer { opacity: 0.5, .. },
            DrawCmd::CustomMaterial {
                material: MaterialId(99),
                opacity: 1.0,
                ..
            },
            DrawCmd::CustomMaterial {
                material: MaterialId(2),
                opacity: 1.0,
                ..
            },
            DrawCmd::PopLayer,
        ]
    ));
}
