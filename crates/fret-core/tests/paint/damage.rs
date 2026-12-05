use fret_core::{
    ClipPath, NodeId, NodeKind, NodeStyle, SurfaceMapping, Transform2d, UiTree,
    behaviors::{Layer, LayerKind},
    layout::{FlexDirection, LayoutPass, Length, Overflow, RootSizing, ViewportMetrics},
    paint::{
        PaintCache, PaintOverlay, PaintOverlayContext, extract_draw_list,
        extract_draw_list_with_damage, extract_draw_list_with_overlay,
    },
    text::{TextEffect, TextLayoutCache, TextShadow, TextStroke, TextStyle},
};
use fret_render::{
    BlendMode, BoxShadow, Color, ColorMatrix, DamageRegion, DrawCmd, DrawList, Isolation,
    QuadDecoration, Rect,
};

const SURFACE: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);

#[derive(Default)]
struct Frame {
    text: TextLayoutCache,
    paint: PaintCache,
    list: DrawList,
}

impl Frame {
    fn extract(&mut self, tree: &UiTree, root: NodeId) -> DamageRegion {
        extract_draw_list_with_damage(
            tree,
            root,
            &mut self.text,
            &mut self.paint,
            1.0,
            &mut self.list,
        )
    }
}

fn place(tree: &mut UiTree, id: NodeId, bounds: Rect) {
    tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
}

fn panel(tree: &mut UiTree, parent: Option<NodeId>, bounds: Rect, color: Color) -> NodeId {
    let style = NodeStyle::default().with(|style| style.background = color);
    let id = if let Some(parent) = parent {
        tree.spawn_child(parent, NodeKind::Box, style).unwrap()
    } else {
        tree.spawn(NodeKind::Box, style)
    };
    place(tree, id, bounds);
    id
}

fn contains(damage: DamageRegion, [x, y]: [f32; 2]) -> bool {
    damage.is_full() || damage.iter().any(|rect| rect.contains(x, y))
}

#[test]
fn signed_ring_damage_covers_escaped_ink_without_unsigned_padding() {
    for (offset, escaped_point) in [(-6.0, [47.0, 30.0]), (-12.0, [43.0, 30.0])] {
        let mut tree = UiTree::new();
        let root = panel(&mut tree, None, SURFACE, Color::WHITE);
        let clip = panel(
            &mut tree,
            Some(root),
            Rect::new(0.0, 0.0, 40.0, 64.0),
            Color::TRANSPARENT,
        );
        tree.node_mut(clip)
            .unwrap()
            .edit_style(|style| style.clip_children = true)
            .unwrap();
        let ring = panel(
            &mut tree,
            Some(clip),
            Rect::new(24.0, 20.0, 22.0, 22.0),
            Color::TRANSPARENT,
        );
        let mut frame = Frame::default();
        assert!(frame.extract(&tree, root).is_full());
        tree.node_mut(ring)
            .unwrap()
            .edit_style(|style| {
                style.decoration = Some(QuadDecoration {
                    ring_width: 8.0,
                    ring_offset: offset,
                    ring_color: Color::BLACK,
                    ..Default::default()
                });
            })
            .unwrap();
        let added = frame.extract(&tree, root);
        assert!(contains(added, escaped_point), "{added:?}");
        assert!(!contains(added, [54.0, 30.0]), "{added:?}");
        assert!(frame.extract(&tree, root).is_empty());
        assert!(tree.remove_subtree(ring));
        assert_eq!(frame.extract(&tree, root), added);
    }
}

#[test]
fn local_changes_report_old_and_new_bounds_and_removals() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let child = panel(
        &mut tree,
        Some(root),
        Rect::new(20.0, 20.0, 18.0, 18.0),
        Color::BLACK,
    );
    let mut frame = Frame::default();

    assert!(frame.extract(&tree, root).is_full());
    assert!(frame.extract(&tree, root).is_empty());
    tree.node_mut(child)
        .unwrap()
        .set_background(Color::from_srgb8(255, 0, 0, 255))
        .unwrap();
    let recolored = frame.extract(&tree, root);
    assert!(contains(recolored, [23.0, 23.0]));
    assert!(recolored.area() < 600.0);

    place(&mut tree, child, Rect::new(80.0, 20.0, 18.0, 18.0));
    let moved = frame.extract(&tree, root);
    assert!(contains(moved, [23.0, 23.0]) && contains(moved, [83.0, 23.0]));
    assert_eq!(moved.iter().len(), 2);
    assert!(moved.area() <= f64::from(SURFACE.width * SURFACE.height) * 0.01);

    assert!(tree.remove_subtree(child));
    let removed = frame.extract(&tree, root);
    assert!(contains(removed, [83.0, 23.0]));
    assert!(removed.area() < 600.0);
    assert!(frame.extract(&tree, root).is_empty());
}

#[test]
fn tracking_is_opt_in_and_history_is_scoped_to_each_tree_and_root() {
    let mut tree = UiTree::new();
    let mut foreign = UiTree::new();
    let first = panel(
        &mut tree,
        None,
        Rect::new(0.0, 0.0, 32.0, 32.0),
        Color::WHITE,
    );
    let second = panel(
        &mut tree,
        None,
        Rect::new(50.0, 0.0, 32.0, 32.0),
        Color::BLACK,
    );
    let other = panel(
        &mut foreign,
        None,
        Rect::new(90.0, 0.0, 32.0, 32.0),
        Color::BLACK,
    );
    assert_eq!(first, other);
    let mut frame = Frame::default();
    let mut extract = |tree: &UiTree, root, cache: &mut PaintCache| {
        extract_draw_list(tree, root, &mut frame.text, cache, 1.0, &mut frame.list);
        cache.damage_region()
    };
    extract(&tree, first, &mut frame.paint);
    assert!(extract(&tree, first, &mut frame.paint).is_full());
    frame.paint.enable_damage_tracking();
    for (tree, id) in [(&tree, first), (&tree, second), (&foreign, other)] {
        assert!(extract(tree, id, &mut frame.paint).is_full());
    }
    for (tree, id) in [(&tree, first), (&foreign, other), (&tree, second)] {
        assert!(extract(tree, id, &mut frame.paint).is_empty());
    }

    assert!(tree.remove_subtree(first));
    assert!(contains(
        extract(&tree, first, &mut frame.paint),
        [8.0, 8.0]
    ));
    assert!(extract(&tree, first, &mut frame.paint).is_empty());
    assert!(extract(&foreign, other, &mut frame.paint).is_empty());
    assert!(extract(&tree, second, &mut frame.paint).is_empty());
}

#[test]
fn scrolled_descendants_damage_the_projected_ink_under_the_clip() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let scroll = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(60.0);
                style.height = Length::Px(40.0);
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    for color in [Color::BLACK, Color::TRANSPARENT] {
        tree.spawn_child(
            scroll,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = color;
                style.width = Length::Px(20.0);
                style.height = Length::Px(25.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    }
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([800.0, 600.0])).for_root(root, RootSizing::Surface),
    );
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    assert!(tree.set_scroll_offset(scroll, [0.0, 10.0]));
    let damage = frame.extract(&tree, root);
    assert!(contains(damage, [10.0, 23.0]) && contains(damage, [10.0, 3.0]));
    assert!(!contains(damage, [10.0, -2.0]) && !contains(damage, [10.0, 36.0]));
    assert!(frame.extract(&tree, root).is_empty());
}

#[test]
fn text_damage_includes_animated_ink_and_shadow_outside_the_layout_box() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::BLACK);
    let text = tree
        .spawn_child(
            root,
            NodeKind::Text("AB\nCD".into()),
            NodeStyle::default().with(|style| style.text_color = Color::WHITE),
        )
        .unwrap();
    let rect = Rect::new(40.0, 50.0, 80.0, 18.0);
    place(&mut tree, text, rect);
    tree.node_mut(text)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.shadow = Some(TextShadow {
                offset: [-24.0, 36.0],
                color: Color::WHITE,
            });
            style.stroke = Some(TextStroke {
                width: 6.0,
                color: Color::BLACK,
            });
            style.text_effect = Some(TextEffect::Wave {
                amplitude: 6.0,
                frequency: 0.2,
                speed: 1.0,
            });
        })))
        .unwrap();
    let mut frame = Frame {
        text: super::ahem(),
        ..Default::default()
    };
    frame.extract(&tree, root);
    let pen = frame.list.glyphs()[0];
    let old_ink = [pen.x - 22.0, pen.y + 34.0];
    assert!(!rect.contains(old_ink[0], old_ink[1]));
    assert!(tree.tick_animations(0.25));
    let damage = frame.extract(&tree, root);
    let pen = frame.list.glyphs()[0];
    let new_ink = [pen.x - 22.0, pen.y + 34.0];
    assert_ne!(old_ink, new_ink);
    assert!(contains(damage, old_ink) && contains(damage, new_ink));
    assert!(!damage.is_full());
    assert!(frame.extract(&tree, root).is_empty());
}

#[test]
fn ancestor_transforms_and_polygon_changes_damage_visible_descendants() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let branch = panel(
        &mut tree,
        Some(root),
        Rect::new(30.0, 20.0, 40.0, 40.0),
        Color::TRANSPARENT,
    );
    panel(
        &mut tree,
        Some(branch),
        Rect::new(30.0, 20.0, 40.0, 40.0),
        Color::BLACK,
    );
    let first = "polygon(0% 0%, 100% 0%, 0% 100%)";
    let second = "polygon(0% 0%, 100% 100%, 0% 100%)";
    let clip = |tree: &mut UiTree, path| {
        tree.node_mut(branch)
            .unwrap()
            .edit_style(|style| style.clip_path = ClipPath::parse(path).unwrap())
            .unwrap()
    };
    clip(&mut tree, first);
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    clip(&mut tree, second);
    let changed = frame.extract(&tree, root);
    assert!(contains(changed, [60.0, 55.0]));
    assert!(changed.area() < 2_000.0);

    tree.node_mut(branch)
        .unwrap()
        .set_transform(Transform2d {
            translate: [85.0, 25.0],
            ..Default::default()
        })
        .unwrap();
    let moved = frame.extract(&tree, root);
    assert!(contains(moved, [35.0, 50.0]) && contains(moved, [120.0, 75.0]));
    assert_eq!(moved.iter().len(), 2);
    assert!(frame.extract(&tree, root).is_empty());
}

#[test]
fn mapped_damage_uses_attachment_coordinates() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::TRANSPARENT);
    let mapping = SurfaceMapping::new(
        [800.0, 600.0],
        Rect::new(100.0, 60.0, 600.0, 400.0),
        2.0,
        2.0,
        [0.0; 4],
    );
    tree.layout(
        LayoutPass::new(mapping.into())
            .with_mapping(mapping)
            .for_root(root, RootSizing::Surface),
    );
    let child = panel(
        &mut tree,
        Some(root),
        Rect::new(10.0, 10.0, 8.0, 8.0),
        Color::WHITE,
    );
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    tree.node_mut(child)
        .unwrap()
        .set_background(Color::BLACK)
        .unwrap();
    let damage = frame.extract(&tree, root);
    assert!(contains(damage, [64.0, 44.0]));
    assert!(!contains(damage, [14.0, 14.0]));
}

#[test]
fn order_changes_and_detached_layers_invalidate_the_affected_paint() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let a = panel(
        &mut tree,
        Some(root),
        Rect::new(20.0, 20.0, 16.0, 16.0),
        Color::BLACK,
    );
    panel(
        &mut tree,
        Some(root),
        Rect::new(24.0, 24.0, 16.0, 16.0),
        Color::WHITE,
    );
    let detached = panel(
        &mut tree,
        None,
        Rect::new(90.0, 20.0, 16.0, 16.0),
        Color::BLACK,
    );
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    tree.node_mut(a)
        .unwrap()
        .edit_style(|style| style.z_index = 1)
        .unwrap();
    let reordered = frame.extract(&tree, root);
    assert!(contains(reordered, [28.0, 28.0]) && reordered.area() < 500.0);

    tree.open_layer(root, Layer::new(detached, LayerKind::Persistent))
        .unwrap();
    assert!(contains(frame.extract(&tree, root), [95.0, 25.0]));
    assert!(frame.extract(&tree, root).is_empty());
    assert!(tree.close_layer(detached));
    assert!(contains(frame.extract(&tree, root), [95.0, 25.0]));
}

#[test]
fn isolated_mask_and_filter_changes_cover_composite_extent() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let group = panel(
        &mut tree,
        Some(root),
        Rect::new(10.0, 10.0, 120.0, 100.0),
        Color::from_srgb8(120, 120, 120, 255),
    );
    tree.node_mut(group)
        .unwrap()
        .edit_style(|style| style.isolation = Isolation::Isolate)
        .unwrap();
    let mask = panel(
        &mut tree,
        Some(group),
        Rect::new(20.0, 20.0, 8.0, 8.0),
        Color::WHITE,
    );
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    tree.node_mut(mask)
        .unwrap()
        .edit_style(|style| style.blend_mode = BlendMode::DstIn)
        .unwrap();
    assert!(contains(frame.extract(&tree, root), [100.0, 80.0]));
    assert!(frame.extract(&tree, root).is_empty());
    assert!(tree.remove_subtree(mask));
    assert!(contains(frame.extract(&tree, root), [100.0, 80.0]));

    let matrix = ColorMatrix::brightness(0.5);
    tree.set_color_matrix(group, Some(matrix)).unwrap();
    assert!(contains(frame.extract(&tree, root), [100.0, 80.0]));
    assert!(frame.extract(&tree, root).is_empty());
}

#[test]
fn alpha_bias_damages_newly_exposed_space_between_isolated_children() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let group = panel(
        &mut tree,
        Some(root),
        Rect::new(20.0, 20.0, 20.0, 20.0),
        Color::TRANSPARENT,
    );
    let mut matrix = ColorMatrix::IDENTITY;
    matrix.rows[3][4] = 0.7;
    tree.set_color_matrix(group, Some(matrix)).unwrap();
    let child = panel(
        &mut tree,
        Some(group),
        Rect::new(30.0, 25.0, 8.0, 8.0),
        Color::BLACK,
    );
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    place(&mut tree, child, Rect::new(100.0, 25.0, 8.0, 8.0));
    let damage = frame.extract(&tree, root);
    assert!(contains(damage, [75.0, 30.0]));
    assert!(!damage.is_full());
}

#[test]
fn backdrop_damage_propagates_through_later_blurs() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let source = panel(
        &mut tree,
        Some(root),
        Rect::new(20.0, 20.0, 8.0, 8.0),
        Color::BLACK,
    );
    for (x, width, radius) in [(31.0, 37.0, 40.0), (70.0, 10.0, 5.0)] {
        let blur = panel(
            &mut tree,
            Some(root),
            Rect::new(x, 20.0, width, 10.0),
            Color::TRANSPARENT,
        );
        tree.node_mut(blur)
            .unwrap()
            .edit_style(|style| style.backdrop_blur = radius)
            .unwrap();
    }
    // This blur's sampling area is far from both the source and the first two filters.
    let far = panel(
        &mut tree,
        Some(root),
        Rect::new(200.0, 20.0, 10.0, 10.0),
        Color::TRANSPARENT,
    );
    tree.node_mut(far)
        .unwrap()
        .edit_style(|style| style.backdrop_blur = 5.0)
        .unwrap();
    let mut frame = Frame::default();
    frame.extract(&tree, root);
    tree.node_mut(source)
        .unwrap()
        .set_background(Color::WHITE)
        .unwrap();
    let damage = frame.extract(&tree, root);
    assert!(contains(damage, [39.0, 25.0]) && contains(damage, [79.0, 25.0]));
    assert!(!contains(damage, [205.0, 25.0]));
    assert!(frame.extract(&tree, root).is_empty());
}

struct Overlay(NodeId, Rect, Color);

impl PaintOverlay for Overlay {
    fn bounds(&self, node: NodeId, _: Rect) -> Option<Rect> {
        (node == self.0).then_some(self.1)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        out.push(DrawCmd::SdfQuad {
            bounds: self.1,
            fill: self.2,
            border_width: Default::default(),
            paint: None,
            opacity: context.opacity,
        });
    }
}

#[test]
fn overlay_changes_track_its_commands_outside_the_node_layout_box() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let owner = panel(
        &mut tree,
        Some(root),
        Rect::new(10.0, 10.0, 16.0, 16.0),
        Color::TRANSPARENT,
    );
    let mut overlay = Overlay(owner, Rect::new(90.0, 90.0, 10.0, 10.0), Color::BLACK);
    let mut frame = Frame::default();
    frame.paint.enable_damage_tracking();
    let mut draw_overlay = |overlay: &mut Overlay| {
        extract_draw_list_with_overlay(
            &tree,
            root,
            &mut frame.text,
            &mut frame.paint,
            1.0,
            &mut frame.list,
            overlay,
        );
        frame.paint.damage_region()
    };
    assert!(draw_overlay(&mut overlay).is_full());
    assert!(draw_overlay(&mut overlay).is_empty());
    overlay.2 = Color::WHITE;
    let changed = draw_overlay(&mut overlay);
    assert!(contains(changed, [93.0, 93.0]) && !contains(changed, [15.0, 15.0]));
    let removed = frame.extract(&tree, root);
    assert!(contains(removed, [93.0, 93.0]) && removed.area() < 300.0);
}

#[test]
fn warmed_incremental_paint_reuses_damage_storage() {
    let mut tree = UiTree::new();
    let root = panel(&mut tree, None, SURFACE, Color::WHITE);
    let badge = panel(
        &mut tree,
        Some(root),
        Rect::new(40.0, 30.0, 14.0, 12.0),
        Color::BLACK,
    );
    tree.node_mut(badge)
        .unwrap()
        .edit_style(|style| {
            style.decoration = Some(QuadDecoration {
                shadows: smallvec::smallvec![BoxShadow {
                    blur: 3.0,
                    offset: [8.0, 3.0],
                    color: Color::BLACK,
                    ..Default::default()
                }],
                ..Default::default()
            });
        })
        .unwrap();
    let text = tree
        .spawn_child(root, NodeKind::Text("AAA".into()), NodeStyle::default())
        .unwrap();
    place(&mut tree, text, Rect::new(150.0, 100.0, 80.0, 20.0));
    let mut frame = Frame {
        text: super::ahem(),
        ..Default::default()
    };
    frame.extract(&tree, root);
    assert!(frame.extract(&tree, root).is_empty());
    place(&mut tree, badge, Rect::new(43.0, 31.0, 14.0, 12.0));
    let count = allocation_counter::measure(|| {
        let damage = frame.extract(&tree, root);
        assert!(contains(damage, [66.0, 35.0]));
        // The badge moves by (3, 1). Its shadow and raster coverage can
        // extend each side by up to 21 logical pixels at this scale.
        assert!(damage.area() <= 59.0 * 55.0, "{damage:?}");
        assert!(!contains(damage, [160.0, 105.0]));
        assert!(frame.extract(&tree, root).is_empty());
    });
    assert_eq!(count.count_total, 0, "{count:?}");
}
