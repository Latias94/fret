use fret_core::layout::{
    EdgeInsets, FlexDirection, LayoutPass, Length, Overflow, Position, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{NodeId, NodeKind, NodeStyle, Transform2d, UiTree, UiValue};
use fret_render::{
    BlendMode, BoxShadow, Color, DrawCmd, DrawList, Icon, IconPath, IconStyle, MaterialId,
    QuadDecoration, Rect, UiSurface,
};

fn child_box(tree: &mut UiTree, parent: NodeId, bounds: Rect, fill: Color) -> NodeId {
    let style = NodeStyle::default().with(|style| style.background = fill);
    let id = tree.spawn_child(parent, NodeKind::Box, style).unwrap();
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(bounds))
        .unwrap();
    id
}

#[test]
fn auto_isolates_a_container_background_and_its_only_overlapping_child() {
    let mut tree = UiTree::new();
    let group = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.background = Color::from_srgb8(34, 34, 34, 255);
        }),
    );
    let label = tree
        .spawn_child(group, NodeKind::Text("Save".into()), NodeStyle::default())
        .unwrap();
    tree.node_mut(group)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 32.0)))
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| node.set_bounds(Rect::new(8.0, 4.0, 80.0, 24.0)))
        .unwrap();
    let mut text = super::ahem();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, group, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [
        DrawCmd::PushLayer { opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::SdfQuad { opacity: 1.0, .. },
        DrawCmd::GlyphRun { color, .. },
        DrawCmd::PopLayer,
    ] if color.a == 1.0));

    tree.node_mut(label)
        .and_then(|mut node| node.set_bounds(Rect::new(120.0, 4.0, 80.0, 24.0)))
        .unwrap();
    extract_draw_list(&tree, group, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [
        DrawCmd::SdfQuad { opacity: 0.5, .. },
        DrawCmd::GlyphRun { color, .. },
    ] if color.a == 0.5));
}

#[test]
fn auto_isolates_overlapping_commands_from_a_single_node() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::custom(MaterialId(7)),
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.background = Color::WHITE;
        }),
    );
    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, node, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushLayer {
                opacity: 0.5,
                blend_mode: BlendMode::SrcOver,
                ..
            },
            DrawCmd::SdfQuad { opacity: 1.0, .. },
            DrawCmd::CustomMaterial { opacity: 1.0, .. },
            DrawCmd::PopLayer,
        ]
    ));

    tree.node_mut(node)
        .and_then(|mut node| node.edit_style(|style| style.background = Color::TRANSPARENT))
        .unwrap();
    extract_draw_list(&tree, node, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::CustomMaterial { opacity: 0.5, .. }]
    ));
}

#[test]
fn snapped_siblings_overlap_with_or_without_a_scroll_offset_elsewhere() {
    let mut tree = UiTree::new();
    let group = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.opacity = 0.5),
    );
    let scroller = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(10.0);
            s.height = Length::Px(10.0);
            s.overflow_y = Overflow::Scroll;
            s.flex_direction = FlexDirection::Column;
        }),
    );
    tree.spawn_child(
        scroller,
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(8.0);
            s.height = Length::Px(30.0);
            s.flex_shrink = 0.0;
        }),
    )
    .unwrap();
    let surface = UiSurface::ScreenOverlay {
        width: 64.0,
        height: 64.0,
        scale_factor: 1.0,
    };
    tree.layout(LayoutPass::new(ViewportMetrics::new([64.0; 2])).for_surface(surface));
    tree.node_mut(group)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 16.0, 16.0))
        .unwrap();
    let first = child_box(
        &mut tree,
        group,
        Rect::new(4.05, 9.05, 0.2, 0.2),
        Color::BLACK,
    );
    child_box(
        &mut tree,
        group,
        Rect::new(4.3, 9.05, 0.2, 0.2),
        Color::WHITE,
    );
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut check = |tree: &UiTree| {
        extract_draw_list(tree, group, &mut text, &mut cache, 1.0, &mut list);
        assert_eq!(list.commands().len(), 4, "{:?}", list.commands());
        assert!(matches!(
            list.commands()[0],
            DrawCmd::PushLayer { opacity: 0.5, .. }
        ));
        assert!(matches!(list.commands()[3], DrawCmd::PopLayer));
    };
    check(&tree);
    assert!(tree.set_scroll_offset(scroller, [0.0, 5.0]));
    check(&tree);

    // Fit first to land in row 9. Snapping the icon's container first would put it in row 8.
    let mut node = tree.node_mut(first).unwrap();
    node.set_kind(NodeKind::Icon(Icon::new([IconPath::new(
        "M0 0H24V24H0Z",
        IconStyle::Fill,
    )])))
    .unwrap();
    node.set_background(Color::TRANSPARENT).unwrap();
    node.set_bounds(Rect::new(4.05, 8.35, 0.2, 0.95)).unwrap();
    check(&tree);
}

#[test]
fn non_finite_decoration_does_not_cull_a_visible_shadow() {
    let mut tree = UiTree::new();
    let clip = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.clip_children = true),
    );
    tree.node_mut(clip)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
        .unwrap();
    let child = child_box(
        &mut tree,
        clip,
        Rect::new(48.0, 8.0, 16.0, 16.0),
        Color::WHITE,
    );
    tree.node_mut(child)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.decoration = Some(QuadDecoration {
                    shadows: smallvec::smallvec![BoxShadow {
                        offset: [-16.0, f32::NAN],
                        spread: f32::INFINITY,
                        color: Color::BLACK,
                        ..Default::default()
                    }],
                    ring_width: f32::INFINITY,
                    ring_color: Color::WHITE,
                    ..Default::default()
                });
            })
        })
        .unwrap();

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        clip,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushClip(_),
            DrawCmd::SdfQuad {
                paint: Some(paint),
                ..
            },
            DrawCmd::PopClip,
        ] if list.quad_paint(*paint).is_some_and(|record| record.decoration.is_some())
    ));
}

#[test]
fn signed_ring_outset_controls_quad_culling() {
    let mut tree = UiTree::new();
    let clip = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.clip_children = true),
    );
    tree.node_mut(clip)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0))
        .unwrap();
    let child = child_box(
        &mut tree,
        clip,
        Rect::new(44.0, 8.0, 16.0, 16.0),
        Color::TRANSPARENT,
    );
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    for (offset, emitted) in [(-6.0, false), (-2.0, true)] {
        tree.node_mut(child)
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
        extract_draw_list(&tree, clip, &mut text, &mut cache, 1.0, &mut list);
        assert_eq!(
            list.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. })),
            emitted,
            "ring offset {offset}"
        );
    }
}

#[test]
fn escaped_ring_crosses_a_nested_clip_for_group_opacity() {
    let mut tree = UiTree::new();
    let group = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.opacity = 0.5),
    );
    tree.node_mut(group)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 80.0))
        .unwrap();
    let clip = child_box(
        &mut tree,
        group,
        Rect::new(0.0, 0.0, 40.0, 40.0),
        Color::TRANSPARENT,
    );
    tree.node_mut(clip)
        .unwrap()
        .edit_style(|style| style.clip_children = true)
        .unwrap();
    let ring = child_box(
        &mut tree,
        clip,
        Rect::new(24.0, 8.0, 16.0, 16.0),
        Color::TRANSPARENT,
    );
    child_box(
        &mut tree,
        group,
        Rect::new(44.0, 8.0, 16.0, 16.0),
        Color::WHITE,
    );

    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    for (offset, opacity, isolated) in [(-2.0, 1.0, true), (-8.0, 0.5, false)] {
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
        extract_draw_list(&tree, group, &mut text, &mut cache, 1.0, &mut list);
        let commands = list.commands();
        assert_eq!(
            matches!(
                commands.first(),
                Some(DrawCmd::PushLayer { opacity: 0.5, .. })
            ),
            isolated,
            "{commands:?}"
        );
        assert_eq!(
            commands
                .iter()
                .filter_map(|cmd| match cmd {
                    DrawCmd::SdfQuad { opacity, .. } => Some(*opacity),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [opacity, opacity]
        );
    }
}

#[test]
fn auto_isolates_overlapping_children_and_folds_opacity_when_they_only_touch() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.opacity = 0.5),
    );
    let group = Rect::new(4.0, 6.0, 80.0, 48.0);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(group))
        .unwrap();
    let translucent = Color::from_linear(0.0, 1.0, 0.0, 0.75);
    child_box(
        &mut tree,
        root,
        Rect::new(4.0, 6.0, 20.0, 16.0),
        Color::BLACK,
    );
    child_box(
        &mut tree,
        root,
        Rect::new(4.0, 22.0, 20.0, 16.0),
        Color::WHITE,
    );
    let moved = child_box(
        &mut tree,
        root,
        Rect::new(24.0, 6.0, 20.0, 32.0),
        translucent,
    );
    tree.node_mut(moved)
        .and_then(|mut node| node.set_opacity(0.75))
        .unwrap();

    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [
        DrawCmd::SdfQuad { fill: Color::BLACK, opacity: 0.5, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 0.5, .. },
        DrawCmd::SdfQuad { fill, opacity: 0.375, .. },
    ] if *fill == translucent));

    tree.node_mut(moved)
        .and_then(|mut node| node.set_bounds(Rect::new(23.0, 6.0, 20.0, 12.0)))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [
        DrawCmd::PushLayer { bounds, opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::SdfQuad { fill: Color::BLACK, opacity: 1.0, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 1.0, .. },
        DrawCmd::SdfQuad { fill, opacity: 0.75, .. },
        DrawCmd::PopLayer,
    ] if *bounds == group && *fill == translucent));

    tree.node_mut(root)
        .and_then(|mut node| node.set_opacity(1.0))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::SdfQuad { opacity: 1.0, .. },
            DrawCmd::SdfQuad { opacity: 1.0, .. },
            DrawCmd::SdfQuad { opacity: 0.75, .. }
        ]
    ));
}

#[test]
fn a_wide_branch_isolates_only_when_rows_overlap_under_inherited_opacity() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.opacity = 0.5),
    );
    let panel = Rect::new(1.0, 2.0, 40.0, 100.0);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 50.0, 120.0)))
        .unwrap();
    let branch = child_box(&mut tree, root, panel, Color::TRANSPARENT);
    let mut rows = Vec::new();
    for row in 0..12 {
        let bounds = Rect::new(2.0, 2.0 + row as f32 * 8.0, 16.0, 8.0);
        rows.push(child_box(&mut tree, branch, bounds, Color::WHITE));
    }

    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert_eq!(list.commands().len(), 12);
    assert!(
        list.commands()
            .iter()
            .all(|draw| matches!(draw, DrawCmd::SdfQuad { opacity: 0.5, .. }))
    );

    tree.node_mut(rows[11])
        .and_then(|mut node| node.set_bounds(Rect::new(2.0, 89.0, 16.0, 8.0)))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [
        DrawCmd::PushLayer { bounds, opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
        children @ ..,
        DrawCmd::PopLayer,
    ] if *bounds == panel && children.len() == 12
        && children.iter().all(|draw| matches!(draw, DrawCmd::SdfQuad { opacity: 1.0, .. }))));
}

#[test]
fn auto_isolation_accounts_for_transformed_overflow_and_child_clips() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.opacity = 0.5),
    );
    let group = Rect::new(0.0, 0.0, 25.0, 50.0);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(group))
        .unwrap();
    let wrapper = child_box(
        &mut tree,
        root,
        Rect::new(0.0, 0.0, 15.0, 50.0),
        Color::TRANSPARENT,
    );
    let moved = child_box(
        &mut tree,
        wrapper,
        Rect::new(0.0, 0.0, 20.0, 20.0),
        Color::BLACK,
    );
    child_box(
        &mut tree,
        root,
        Rect::new(30.0, 0.0, 20.0, 20.0),
        Color::WHITE,
    );
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::SdfQuad { opacity: 0.5, .. },
            DrawCmd::SdfQuad { opacity: 0.5, .. }
        ]
    ));

    let transform = Transform2d {
        translate: [22.0, 0.0],
        ..Default::default()
    };
    tree.node_mut(moved)
        .and_then(|mut node| node.set_transform(transform))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushLayer { bounds, opacity: 0.5, .. },
            DrawCmd::PushTransform(_),
            DrawCmd::SdfQuad {
                fill: Color::BLACK,
                opacity: 1.0,
                ..
            },
            DrawCmd::PopTransform,
            DrawCmd::SdfQuad {
                fill: Color::WHITE,
                opacity: 1.0,
                ..
            },
            DrawCmd::PopLayer,
        ] if *bounds == group
    ));

    tree.node_mut(wrapper)
        .and_then(|mut node| node.set_opacity(0.0))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::SdfQuad {
            fill: Color::WHITE,
            opacity: 0.5,
            ..
        }]
    ));
    tree.node_mut(wrapper)
        .and_then(|mut node| node.set_opacity(1.0))
        .unwrap();
    tree.node_mut(wrapper)
        .and_then(|mut node| node.edit_style(|style| style.clip_children = true))
        .unwrap();
    extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushClip(_),
            DrawCmd::PushTransform(_),
            DrawCmd::PopTransform,
            DrawCmd::PopClip,
            DrawCmd::SdfQuad {
                fill: Color::WHITE,
                opacity: 0.5,
                ..
            },
        ]
    ));
}

#[test]
fn nested_explicit_and_blend_layers_restore_their_parent_opacity() {
    let mut tree = UiTree::new();
    let outer = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.background = Color::WHITE;
        }),
    );
    assert!(
        tree.node_mut(outer)
            .is_ok_and(|mut node| node.apply_property("isolate-layer", &UiValue::Bool(true)))
    );
    let outer_bounds = Rect::new(10.0, 12.0, 64.0, 48.0);
    tree.node_mut(outer)
        .and_then(|mut node| node.set_bounds(outer_bounds))
        .unwrap();
    let offset = [100.0, -12.0];
    tree.node_mut(outer)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: offset,
                ..Default::default()
            })
        })
        .unwrap();
    let branch = child_box(
        &mut tree,
        outer,
        Rect::new(20.0, 22.0, 30.0, 25.0),
        Color::TRANSPARENT,
    );
    tree.node_mut(branch)
        .and_then(|mut node| node.set_opacity(0.5))
        .unwrap();
    let inner_bounds = Rect::new(22.0, 24.0, 8.0, 8.0);
    let inner = tree
        .spawn_child(
            branch,
            NodeKind::custom(MaterialId(7)),
            NodeStyle::default(),
        )
        .unwrap();
    tree.node_mut(inner)
        .and_then(|mut node| node.set_bounds(inner_bounds))
        .unwrap();
    assert!(tree.node_mut(inner).is_ok_and(|mut node| node.apply_property("blend-mode", &UiValue::Str("screen".into()))));
    tree.node_mut(inner)
        .and_then(|mut node| node.set_opacity(0.5))
        .unwrap();
    child_box(
        &mut tree,
        branch,
        Rect::new(32.0, 24.0, 8.0, 8.0),
        Color::BLACK,
    );
    child_box(
        &mut tree,
        outer,
        Rect::new(52.0, 44.0, 8.0, 8.0),
        Color::WHITE,
    );

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        outer,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.is_balanced());
    assert!(matches!(list.commands(), [
        DrawCmd::PushTransform(transform),
        DrawCmd::PushLayer { bounds: outer_hint, opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 1.0, .. },
        DrawCmd::PushLayer { bounds: inner_hint, opacity: 0.25, blend_mode: BlendMode::Screen, .. },
        DrawCmd::CustomMaterial { material: MaterialId(7), opacity: 1.0, .. },
        DrawCmd::PopLayer,
        DrawCmd::SdfQuad { fill: Color::BLACK, opacity: 0.5, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 1.0, .. },
        DrawCmd::PopLayer,
        DrawCmd::PopTransform,
    ] if *outer_hint == outer_bounds && *inner_hint == inner_bounds && list.transform(*transform).unwrap()[3][..2] == offset));
}

#[test]
fn pruning_a_layer_child_clip_preserves_the_scroll_scope_and_following_siblings() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(50.0);
            style.height = Length::Px(50.0);
            style.clip_children = true;
            style.overflow_y = Overflow::Scroll;
        }),
    );
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("isolate-layer", &UiValue::Bool(true)))
    );
    let absolute = |left, top| {
        NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.width = Length::Px(20.0);
            style.height = Length::Px(20.0);
            style.inset = EdgeInsets {
                left: Some(Length::Px(left)),
                top: Length::Px(top),
                ..Default::default()
            };
        })
    };
    let panel = tree
        .spawn_child(
            root,
            NodeKind::Box,
            absolute(55.0, 20.0).with(|style| {
                style.clip_children = true;
                style.decoration = Some(QuadDecoration {
                    shadows: smallvec::smallvec![BoxShadow {
                        blur: 4.0,
                        color: Color::BLACK,
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                style.opacity = 0.5;
            }),
        )
        .unwrap();
    assert!(
        tree.node_mut(panel)
            .is_ok_and(|mut node| node.apply_property("isolate-layer", &UiValue::Bool(true)))
    );
    tree.spawn_child(
        panel,
        NodeKind::Box,
        absolute(-30.0, 0.0).with(|style| style.background = Color::BLACK),
    )
    .unwrap();
    tree.spawn_child(
        root,
        NodeKind::Box,
        absolute(0.0, 40.0).with(|style| style.background = Color::WHITE),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([50.0, 50.0])));
    assert!(tree.set_scroll_offset(root, [0.0, 10.0]));

    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.is_balanced());
    assert!(matches!(list.commands(), [
        DrawCmd::PushLayer { opacity: 1.0, blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::PushClip(_), DrawCmd::PushTransform(scroll),
        DrawCmd::PushLayer { bounds, opacity: 0.5, blend_mode: BlendMode::SrcOver, .. },
        DrawCmd::SdfQuad { paint: Some(paint), opacity: 1.0, .. }, DrawCmd::PopLayer,
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 1.0, .. },
        DrawCmd::PopTransform, DrawCmd::PopClip, DrawCmd::PopLayer,
    ] if *bounds == Rect::new(55.0, 20.0, 20.0, 20.0) && list.transform(*scroll).unwrap()[3][..2] == [0.0, -10.0]
        && super::quad_shadows(&list, *paint).first().is_some_and(|shadow| shadow.blur == 4.0)));
}
