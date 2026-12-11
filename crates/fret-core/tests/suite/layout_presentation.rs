use super::common::fixed;

use fret_core::layout::{
    AlignItems, Direction, Display, FlexDirection, LayoutPass, Length, Overflow, OverflowAnchor,
    Position, ScrollMode, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Rect, UvRect};

fn pass() -> LayoutPass<'static> {
    LayoutPass::new(ViewportMetrics::new([300.0, 200.0]))
}

fn draw(tree: &UiTree, root: NodeId) -> DrawList {
    let mut list = DrawList::new();
    extract_draw_list(
        tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.is_balanced());
    list
}

#[test]
fn reveal_preserves_children_moves_siblings_and_clips_at_zero() {
    for display in [Display::Flex, Display::Grid] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(160.0, 160.0).with(|style| {
                style.display = display;
                style.flex_direction = FlexDirection::Column;
                style.align_content = Some(fret_core::layout::AlignContent::START);
            }),
        );
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(90.0, 80.0).with(|style| {
                    style.reveal_height = Some(0.5);
                    style.padding = fret_core::layout::EdgeInsets::all(Length::Px(4.0));
                    style.border_width = 2.0;
                    style.flex_direction = FlexDirection::Column;
                }),
            )
            .unwrap();
        let child = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                fixed(70.0, 68.0).with(|style| {
                    style.background = Color::WHITE;
                }),
            )
            .unwrap();
        let next = tree
            .spawn_child(root, NodeKind::Box, fixed(90.0, 15.0))
            .unwrap();
        tree.layout(pass());
        assert_eq!(tree.local_bounds(panel).unwrap().height, 40.0);
        assert_eq!(
            tree.local_bounds(child),
            Some(Rect::new(6.0, 6.0, 70.0, 68.0))
        );
        assert_eq!(tree.local_bounds(next).unwrap().y, 40.0);
        assert_eq!(tree.layout_metrics(panel)[3], 68.0);
        assert_eq!(tree.hit_test(root, [10.0, 30.0]), Some(child));
        assert_ne!(tree.hit_test(root, [10.0, 60.0]), Some(child));
        let list = draw(&tree, root);
        assert!(list.commands().iter().any(|cmd| matches!(cmd, DrawCmd::PushClip(ClipShape::Box(shape)) if !shape.resolve(None).contains([10.0, 60.0]))));

        assert!(
            tree.node_mut(panel)
                .unwrap()
                .apply_property("reveal-height", &UiValue::F64(-0.25))
        );
        tree.layout(pass());
        assert_eq!(tree.local_bounds(panel).unwrap().height, 0.0);
        assert_eq!(tree.local_bounds(next).unwrap().y, 0.0);
        assert_eq!(tree.local_bounds(child).unwrap().height, 68.0);
        assert_ne!(tree.hit_test(root, [10.0, 10.0]), Some(child));
        assert!(
            !draw(&tree, root)
                .commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE))
        );
    }
}

#[test]
fn sticky_scroll_updates_draw_and_hit_and_respects_the_containing_block() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 60.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let section = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 100.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        )
        .unwrap();
    tree.spawn_child(section, NodeKind::Box, fixed(90.0, 20.0))
        .unwrap();
    let sticky = tree
        .spawn_child(
            section,
            NodeKind::Box,
            fixed(90.0, 20.0).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Percent(10.0);
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    tree.spawn_child(root, NodeKind::Box, fixed(100.0, 200.0))
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.bounds(sticky).unwrap().y, 20.0);
    assert!(tree.set_scroll_offset(root, [0.0, 50.0]));
    assert!(!tree.needs_layout(&pass()));
    assert_eq!(
        tree.visual_bounds(sticky),
        Some(Rect::new(0.0, 6.0, 90.0, 20.0))
    );
    assert_eq!(tree.hit_test(root, [10.0, 8.0]), Some(sticky));
    let list = draw(&tree, root);
    let mut transform_y = vec![0.0];
    let mut painted = None;
    for cmd in list.commands() {
        match *cmd {
            DrawCmd::PushTransform(id) => {
                transform_y.push(transform_y.last().unwrap() + list.transform(id).unwrap()[3][1])
            }
            DrawCmd::PopTransform => {
                transform_y.pop();
            }
            DrawCmd::SdfQuad { bounds, fill, .. } if fill == Color::WHITE => {
                painted = Some(bounds.y + transform_y.last().unwrap())
            }
            _ => {}
        }
    }
    assert_eq!(painted, Some(6.0));
    assert!(tree.set_scroll_offset(root, [0.0, 88.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, -8.0);
}

#[test]
fn sticky_resolves_insets_in_transformed_scrollport_space() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 60.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let section = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 150.0).with(|style| {
                style.flex_direction = FlexDirection::Column;
            }),
        )
        .unwrap();
    tree.spawn_child(section, NodeKind::Box, fixed(90.0, 50.0))
        .unwrap();
    let sticky = tree
        .spawn_child(
            section,
            NodeKind::Box,
            fixed(90.0, 20.0).with(|style| {
                style.position = Position::Sticky;
                style.inset.top = Length::Px(6.0);
            }),
        )
        .unwrap();
    tree.layout(pass());
    assert!(tree.set_scroll_offset(root, [0.0, 40.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 10.0);

    assert!(
        tree.node_mut(section)
            .unwrap()
            .apply_property("translate-y", &UiValue::I64(-30))
    );
    assert!(!tree.needs_layout(&pass()));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 6.0);
    assert!(tree.set_scroll_offset(root, [0.0, 70.0]));
    assert_eq!(tree.visual_bounds(sticky).unwrap().y, 6.0);
    assert_eq!(tree.hit_test(root, [10.0, 9.0]), Some(sticky));
}

#[test]
fn sticky_prefers_inline_start_when_opposing_insets_conflict() {
    for (direction, expected_x) in [(Direction::Ltr, 20.0), (Direction::Rtl, 10.0)] {
        let mut tree = UiTree::new();
        tree.set_root_language(direction, None);
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 60.0).with(|style| {
                style.overflow_x = Overflow::Scroll;
                style.flex_direction = FlexDirection::Column;
                style.align_items = AlignItems::CENTER;
            }),
        );
        let section = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(160.0, 40.0).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.align_items = AlignItems::CENTER;
                }),
            )
            .unwrap();
        let sticky = tree
            .spawn_child(
                section,
                NodeKind::Box,
                fixed(70.0, 20.0).with(|style| {
                    style.position = Position::Sticky;
                    style.inset.left = Some(Length::Px(20.0));
                    style.inset.right = Some(Length::Px(20.0));
                }),
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
        assert_eq!(tree.bounds(sticky).unwrap().x, 15.0);
        assert_eq!(tree.visual_bounds(sticky).unwrap().x, expected_x);
    }
}

#[test]
fn reserve_keeps_gutters_stable_and_excludes_them_from_child_hits() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 80.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.scroll_mode = ScrollMode::Reserve;
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let child = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(40.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    tree.layout(pass());
    let viewport = Rect::new(0.0, 0.0, 88.0, 80.0);
    assert_eq!(tree.scroll_viewport_rect(root), Some(viewport));
    assert_eq!(tree.content_bounds(root), Some(viewport));
    assert_eq!(tree.scroll_limit(root), [0.0, 0.0]);
    assert_eq!(tree.bounds(child).unwrap().width, 88.0);
    assert!(
        tree.node_mut(child)
            .unwrap()
            .apply_property("height", &UiValue::I64(240))
    );
    tree.layout(pass());
    assert_eq!(tree.bounds(child).unwrap().width, 88.0);
    assert_eq!(tree.scroll_viewport_rect(root), Some(viewport));
    assert_eq!(tree.scroll_limit(root), [0.0, 160.0]);
    assert!(
        tree.node_mut(child)
            .unwrap()
            .apply_property("width", &UiValue::I64(100))
    );
    tree.layout(pass());
    assert_eq!(tree.bounds(child).unwrap().width, 100.0);
    assert_eq!(tree.hit_test(root, [86.0, 20.0]), Some(child));
    assert_ne!(tree.hit_test(root, [92.0, 20.0]), Some(child));
    assert!(draw(&tree, root).commands().iter().any(|cmd| matches!(cmd,
        DrawCmd::PushClip(ClipShape::Box(shape))
            if shape.resolve(None).contains([86.0, 20.0]) && !shape.resolve(None).contains([92.0, 20.0])
    )));
}

#[test]
fn scroll_content_extent_sets_signed_limits_and_gutters_without_children() {
    let mut tree = UiTree::new();
    tree.set_root_language(Direction::Rtl, None);
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 80.0).with(|style| {
            style.overflow_x = Overflow::Auto;
            style.overflow_y = Overflow::Auto;
        }),
    );
    tree.node_mut(root)
        .unwrap()
        .set_scroll_content_extent([210.0, 120.0])
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.scroll_limit(root), [-122.0, 52.0]);
    assert_eq!(tree.layout_metrics(root), [100.0, 80.0, 210.0, 120.0]);
    assert!(tree.children(root).is_empty());
    assert!(tree.set_scroll_offset(root, [-90.0, 34.0]));

    let revision = tree.surface_geometry_revision(root);
    tree.node_mut(root)
        .unwrap()
        .set_scroll_content_extent([0.0; 2])
        .unwrap();
    tree.layout(pass());
    assert_eq!(tree.scroll_limit(root), [0.0; 2]);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    assert_ne!(tree.surface_geometry_revision(root), revision);
}

#[test]
fn responsive_calcs_follow_a_reparented_subtree_between_settled_surfaces() {
    use fret_core::layout::RootSizing;

    let mut tree = UiTree::new();
    let old_root = tree.spawn(NodeKind::Box, fixed(200.0, 100.0));
    let new_root = tree.spawn(NodeKind::Box, fixed(400.0, 100.0));
    let branch = tree
        .spawn_child(old_root, NodeKind::Box, fixed(100.0, 40.0))
        .unwrap();
    let mut style = NodeStyle::default();
    assert!(style.apply_property("width", &UiValue::from("calc(25% + 10vw)")));
    let leaf = tree.spawn_child(branch, NodeKind::Box, style).unwrap();
    let old_pass = || {
        LayoutPass::new(ViewportMetrics::new([200.0, 100.0]))
            .for_root(old_root, RootSizing::Surface)
    };
    let new_pass = || {
        LayoutPass::new(ViewportMetrics::new([400.0, 100.0]))
            .for_root(new_root, RootSizing::Surface)
    };
    tree.layout(old_pass());
    tree.layout(new_pass());
    assert_eq!(tree.local_bounds(leaf).unwrap().width, 45.0);
    tree.append_child(new_root, branch).unwrap();
    tree.layout(new_pass());
    assert_eq!(tree.local_bounds(leaf).unwrap().width, 65.0);
}

#[test]
fn revealed_flex_item_scales_its_grown_size_and_keeps_full_child_layout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        fixed(100.0, 200.0).with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            fixed(100.0, 80.0).with(|style| {
                style.flex_grow = 1.0;
                style.reveal_height = Some(1.0);
            }),
        )
        .unwrap();
    let inner = tree
        .spawn_child(
            panel,
            NodeKind::Box,
            fixed(50.0, 0.0).with(|style| {
                style.height = Length::Percent(100.0);
            }),
        )
        .unwrap();
    let sibling = tree
        .spawn_child(root, NodeKind::Box, fixed(100.0, 40.0))
        .unwrap();
    for (factor, full) in [
        (1.0, 160.0),
        (0.99, 160.0),
        (0.5, 160.0),
        (0.5, 200.0),
        (0.0, 200.0),
    ] {
        let _ = tree
            .node_mut(root)
            .unwrap()
            .apply_property("height", &UiValue::F64(full + 40.0));
        let _ = tree
            .node_mut(panel)
            .unwrap()
            .apply_property("reveal-height", &UiValue::F64(factor));
        tree.layout(pass());
        let expected = (full * factor) as f32;
        assert!((tree.local_bounds(panel).unwrap().height - expected).abs() < 0.001);
        assert!((tree.local_bounds(sibling).unwrap().y - expected).abs() < 0.001);
        assert_eq!(tree.local_bounds(inner).unwrap().height, full as f32);
    }
}

#[test]
fn scroll_anchor_preserves_visible_content_on_prepend_and_honors_none() {
    for (anchor, expected) in [(OverflowAnchor::Auto, 55.0), (OverflowAnchor::None, 30.0)] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 60.0).with(|style| {
                style.overflow_y = Overflow::Scroll;
                style.overflow_anchor = anchor;
            }),
        );
        let content = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.flex_direction = FlexDirection::Column;
                }),
            )
            .unwrap();
        let first = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 25.0))
            .unwrap();
        let visible = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 100.0))
            .unwrap();
        tree.layout(pass());
        assert!(tree.set_scroll_offset(root, [0.0, 30.0]));
        let before = tree.visual_bounds(visible).unwrap().y;
        let next = tree
            .spawn_child(content, NodeKind::Box, fixed(100.0, 25.0))
            .unwrap();
        tree.reorder_children(content, &[next, first, visible])
            .unwrap();
        tree.layout(pass());
        assert_eq!(tree.scroll_offset(root)[1], expected);
        assert_eq!(
            tree.visual_bounds(visible).unwrap().y,
            before + 55.0 - expected
        );
    }
}

#[test]
fn scroll_anchor_skips_descendants_outside_ancestor_clips() {
    for reveal in [Some(0.5), None] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(100.0, 80.0).with(|style| {
                style.overflow_y = Overflow::Scroll;
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let panel = tree
            .spawn_child(
                root,
                NodeKind::Box,
                fixed(100.0, if reveal.is_some() { 100.0 } else { 50.0 }).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.reveal_height = reveal;
                    if reveal.is_none() {
                        style.overflow_y = Overflow::Hidden;
                    }
                }),
            )
            .unwrap();
        let spacer = tree
            .spawn_child(
                panel,
                NodeKind::Box,
                fixed(100.0, 60.0).with(|style| {
                    style.overflow_anchor = OverflowAnchor::None;
                }),
            )
            .unwrap();
        tree.spawn_child(panel, NodeKind::Box, fixed(100.0, 20.0))
            .unwrap();
        tree.spawn_child(root, NodeKind::Box, fixed(100.0, 150.0))
            .unwrap();
        tree.layout(pass());
        assert!(tree.set_scroll_offset(root, [0.0, 30.0]));
        assert!(
            tree.node_mut(spacer)
                .unwrap()
                .apply_property("height", &UiValue::I64(70))
        );
        tree.layout(pass());
        assert_eq!(tree.scroll_offset(root), [0.0, 30.0]);
    }
}

#[test]
fn viewport_resolution_and_resize_events_follow_settled_layout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::viewport(None, UvRect::FULL, true),
        fixed(160.0, 90.0),
    );
    tree.set_resize_observer(root, true).unwrap();
    tree.layout(pass());
    let initial = Rect::new(0.0, 0.0, 160.0, 90.0);
    assert_eq!(tree.drain_resized_nodes(), vec![(root, initial)]);
    assert_eq!(tree.viewport_target_size(root), Some([160.0, 90.0]));
    assert!(tree.set_viewport_stretch_shrink(root, 2.0).unwrap());
    assert_eq!(tree.viewport_target_size(root), Some([80.0, 45.0]));
    assert_eq!(tree.viewport_content_rect(root), Some(initial));
    assert!(tree.set_viewport_stretch_shrink(root, f32::NAN).unwrap());
    tree.layout(pass());
    assert!(tree.drain_resized_nodes().is_empty());
    assert_eq!(tree.viewport_target_size(root), Some([160.0, 90.0]));
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("width", &UiValue::I64(200))
    );
    tree.layout(pass());
    assert_eq!(
        tree.drain_resized_nodes(),
        vec![(root, Rect::new(0.0, 0.0, 200.0, 90.0))]
    );
    assert!(
        tree.node_mut(root)
            .unwrap()
            .apply_property("width", &UiValue::I64(230))
    );
    tree.layout(pass());
    assert!(tree.remove_subtree(root));
    assert!(tree.drain_resized_nodes().is_empty());
    assert!(tree.set_resize_observer(root, true).is_err());
}
