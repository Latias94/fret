use std::sync::Arc;

use font_test_data::AHEM;
use fret_core::layout::{
    Display, EdgeInsets, FlexDirection, InlineEdgePrecedence, LayoutDirection, LayoutPass, Length,
    Overflow, Position, ViewportMetrics,
};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{Blob, GenericFamily, TextLayoutCache, TextStyle};
use fret_core::{
    DirtyFlags, InputEvent, NodeKind, NodeStyle, PointerId, ResourceStatus, TextureResolution,
    TextureResource, UiTree, UiValue,
};
use fret_render::{
    Affine2d, BorderColors, BoxShadow, ClipShape, Color, ColorMatrix, Corners, DrawCmd, DrawList,
    GlyphRunSource, MaterialId, NineSliceInsets, QuadDecoration, QuadPaintId, Rect, SnapMode,
    TextureFit, TextureId, TextureSampling, UvRect,
};

#[path = "paint/damage.rs"]
mod damage;
#[path = "paint/isolation.rs"]
mod isolation;

fn quad_shadows(list: &DrawList, paint: QuadPaintId) -> &[BoxShadow] {
    list.quad_paint(paint)
        .and_then(|paint| paint.decoration)
        .and_then(|id| list.decoration(id))
        .map_or(&[], |decoration| decoration.shadows)
}

#[test]
fn pixel_snap_opt_out_preserves_fractional_bounds_for_one_subtree() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let parent = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = Color::WHITE;
                style.pixel_snap = Some(false);
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(
            parent,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = Color::BLACK;
                style.pixel_snap = Some(true);
            }),
        )
        .unwrap();
    let sibling = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    let bounds = [
        Rect::new(0.25, 0.75, 12.25, 8.5),
        Rect::new(2.25, 3.25, 4.5, 2.75),
        Rect::new(15.25, 0.75, 4.75, 8.5),
    ];
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 24.0, 16.0))
        .unwrap();
    for (node, rect) in [parent, child, sibling].into_iter().zip(bounds) {
        tree.node_mut(node).unwrap().set_bounds(rect).unwrap();
    }
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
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
        DrawCmd::PushTransform(transform),
        DrawCmd::SdfQuad { bounds: outer, .. },
        DrawCmd::SdfQuad { bounds: inner, .. },
        DrawCmd::PopTransform,
        DrawCmd::SdfQuad { bounds: next, .. },
    ] = list.commands()
    else {
        panic!(
            "expected a single preserve scope for both boxes: {:?}",
            list.commands()
        );
    };
    assert_eq!(list.transform_snap(*transform), Some(SnapMode::Preserve));
    assert_eq!(
        list.transform(*transform),
        Some(&Affine2d::IDENTITY.matrix())
    );
    assert_eq!([*outer, *inner, *next], bounds);
}

#[test]
fn physical_and_logical_border_colors_follow_border_precedence_in_both_directions() {
    let mut tree = UiTree::new();
    let physical = Color::from_srgb8(255, 0, 0, 255);
    let start = Color::from_srgb8(0, 0, 255, 255);
    let end = Color::from_srgb8(0, 255, 0, 255);
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(32.0);
            style.height = Length::Px(32.0);
            style.border_width = 2.0;
            style.border_color = Color::WHITE;
            style.border_color_overrides = [Some(physical), None, Some(Color::TRANSPARENT), None];
            style.border_inline_colors = [Some(start), Some(end)];
            style.border_color_edge_precedence = InlineEdgePrecedence::from_order([3, 1, 2, 0]);
        }),
    );
    for (direction, left, right) in [
        (LayoutDirection::Ltr, start, end),
        (LayoutDirection::Rtl, physical, start),
    ] {
        tree.node_mut(root)
            .unwrap()
            .edit_style(|style| style.direction = direction)
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([32.0; 2])));
        extract_draw_list(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let [
            DrawCmd::SdfQuad {
                paint: Some(paint), ..
            },
        ] = list.commands()
        else {
            panic!("expected a bordered quad");
        };
        let decoration = list.quad_paint(*paint).unwrap().decoration.unwrap();
        assert_eq!(
            list.decoration(decoration).unwrap().border_colors,
            Some(BorderColors {
                left,
                right,
                top: Color::TRANSPARENT,
                bottom: Color::WHITE
            })
        );
    }
}

#[test]
fn sprite_and_fitted_viewport_emit_their_texture_sampling() {
    let mut tree = UiTree::new();
    let texture = TextureId(1);
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let sprite = tree
        .spawn_child(
            root,
            NodeKind::Sprite {
                texture,
                uv: UvRect::FULL,
                nine_slice: None,
            },
            NodeStyle::default(),
        )
        .unwrap();
    let viewport = tree
        .spawn_child(
            root,
            NodeKind::viewport(Some(texture), UvRect::FULL, false),
            NodeStyle::default().with(|style| style.corners = Corners::all(2.0)),
        )
        .unwrap();
    for (node, bounds) in [
        (root, Rect::new(0.0, 0.0, 32.0, 16.0)),
        (sprite, Rect::new(0.0, 0.0, 16.0, 16.0)),
        (viewport, Rect::new(16.0, 0.0, 16.0, 16.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    }
    assert_eq!(tree.texture_sampling(sprite), TextureSampling::Linear);
    assert!(
        tree.node_mut(sprite)
            .unwrap()
            .apply_property("sampling", &UiValue::from("nearest"))
    );
    assert!(
        tree.node_mut(sprite)
            .unwrap()
            .apply_property("fit", &UiValue::from("scale_down"))
    );
    let mut view = tree.node_mut(viewport).unwrap();
    view.set_texture_sampling(TextureSampling::Nearest).unwrap();
    view.set_viewport_content_size(Some([8.0, 4.0])).unwrap();
    assert!(view.set_viewport_fit(TextureFit::ScaleDown).unwrap());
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
        DrawCmd::Sprite {
            paint: Some(sprite),
            ..
        },
        DrawCmd::ExternalTexture {
            bounds,
            paint: Some(viewport),
            ..
        },
    ] = list.commands()
    else {
        panic!("expected the sprite and viewport");
    };
    assert_eq!(list.texture_fit(*sprite), Some(TextureFit::ScaleDown));
    assert_eq!(
        list.texture_paint(*sprite).unwrap().sampling,
        TextureSampling::Nearest
    );
    let paint = list.texture_paint(*viewport).unwrap();
    assert_eq!(paint.sampling, TextureSampling::Nearest);
    assert_eq!(paint.corners, Corners::all(2.0));
    assert_eq!(*bounds, Rect::new(20.0, 6.0, 8.0, 4.0));
}

#[test]
fn boxless_contents_clip_does_not_clip_its_child_in_paint_or_hit_testing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let wrapper = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.display = Display::Contents;
                style.clip_path = fret_core::ClipPath::polygon(&[
                    [Length::Percent(0.0), Length::Percent(0.0)],
                    [Length::Percent(100.0), Length::Percent(0.0)],
                    [Length::Percent(0.0), Length::Percent(100.0)],
                ]);
            }),
        )
        .unwrap();
    let child = tree
        .spawn_child(
            wrapper,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(40.0);
                style.height = Length::Px(30.0);
                style.background = Color::WHITE;
            }),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])));
    let bounds = tree.bounds(child).unwrap();
    assert_eq!(
        tree.hit_test(root, [bounds.x + 5.0, bounds.y + 5.0]),
        Some(child)
    );
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::default(),
        1.0,
        &mut list,
    );
    assert!(matches!(
        list.commands(),
        [DrawCmd::SdfQuad {
            fill: Color::WHITE,
            ..
        }]
    ));
}

fn ahem() -> TextLayoutCache {
    let mut cache = TextLayoutCache::new();
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    cache
}

#[test]
fn decorated_frame_reuses_shadow_and_stop_storage_without_allocating() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.decoration = Some(QuadDecoration {
                shadows: (0..5)
                    .map(|index| BoxShadow {
                        blur: index as f32,
                        color: Color::BLACK,
                        ..BoxShadow::default()
                    })
                    .collect(),
                gradient: Some(fret_render::Gradient::Linear {
                    angle: 0.0,
                    stops: (0..6)
                        .map(|index| fret_render::GradientStop {
                            color: Color::WHITE,
                            offset: index as f32 / 5.0,
                        })
                        .collect(),
                    color_space: Default::default(),
                }),
                ..QuadDecoration::default()
            });
        }),
    );
    tree.node_mut(node)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 120.0, 60.0))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut frame = || extract_draw_list(&tree, node, &mut text, &mut cache, 1.0, &mut list);
    frame();
    frame();
    let allocations = allocation_counter::measure(|| {
        for _ in 0..8 {
            frame();
        }
    });
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    let [
        DrawCmd::SdfQuad {
            paint: Some(paint), ..
        },
    ] = list.commands()
    else {
        panic!("expected a decorated quad");
    };
    let decoration = list
        .decoration(list.quad_paint(*paint).unwrap().decoration.unwrap())
        .unwrap();
    assert_eq!(decoration.shadows.len(), 5);
    assert_eq!(decoration.gradient.as_ref().unwrap().stops().len(), 6);
}

#[test]
fn matrix_isolation_and_backdrop_saturation_remain_separate_paint_operations() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = Color::WHITE;
            style.backdrop_blur = 2.0;
        }),
    );
    tree.node_mut(node)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 40.0, 30.0))
        .unwrap();
    tree.set_backdrop_saturation(node, 0.0).unwrap();
    let matrix = ColorMatrix::grayscale(1.0);
    tree.set_color_matrix(node, Some(matrix)).unwrap();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, node, &mut text, &mut cache, 1.0, &mut list);
    let [
        DrawCmd::PushLayer {
            color_matrix: Some(filter),
            ..
        },
        DrawCmd::BackdropBlur {
            saturation: 0.0, ..
        },
        DrawCmd::SdfQuad { .. },
        DrawCmd::PopLayer,
    ] = list.commands()
    else {
        panic!(
            "unexpected filter and backdrop commands: {:?}",
            list.commands()
        );
    };
    assert_eq!(list.color_matrix(*filter), Some(&matrix));

    tree.set_color_matrix(node, Some(ColorMatrix::IDENTITY))
        .unwrap();
    tree.set_backdrop_saturation(node, 1.0).unwrap();
    extract_draw_list(&tree, node, &mut text, &mut cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::BackdropBlur {
                saturation: 1.0,
                ..
            },
            DrawCmd::SdfQuad { .. }
        ]
    ));
}

#[test]
fn unresolved_textures_paint_fallbacks_and_do_not_emit_missing_handles() {
    for kind in [
        NodeKind::Sprite {
            texture: TextureId(0),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeKind::viewport(None, UvRect::FULL, false),
    ] {
        let mut tree = UiTree::new();
        let node = tree.spawn(kind, NodeStyle::default());
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 40.0, 30.0))
            .unwrap();
        let mut text = TextLayoutCache::new();
        let mut cache = PaintCache::new();
        let mut list = DrawList::new();
        for (resource, status, expected) in [
            (TextureResolution::Loading, ResourceStatus::Loading, None),
            (
                TextureResolution::Ready(TextureId(1)),
                ResourceStatus::Ready,
                Some(TextureId(1)),
            ),
            (TextureResolution::Error, ResourceStatus::Error, None),
        ] {
            tree.set_texture_resource(
                node,
                TextureResource {
                    resolution: Some(resource),
                    fallback_color: Some(Color::WHITE),
                    ..Default::default()
                },
            )
            .unwrap();
            extract_draw_list(&tree, node, &mut text, &mut cache, 1.0, &mut list);
            assert_eq!(tree.resource_status(node), Some(status));
            match list.commands() {
                [DrawCmd::Sprite { texture, .. } | DrawCmd::ExternalTexture { texture, .. }] => {
                    assert_eq!(Some(*texture), expected);
                }
                [
                    DrawCmd::SdfQuad {
                        fill: Color::WHITE, ..
                    },
                ] => assert_eq!(None, expected),
                actual => panic!("unexpected fallback draw commands: {actual:?}"),
            }
        }
    }
}

#[test]
fn semantic_lines_resolve_colliding_node_ids_and_reject_retired_nodes() {
    let mut first = UiTree::new();
    let mut second = UiTree::new();
    let id = first.spawn(NodeKind::Text("AA".into()), NodeStyle::default());
    let foreign = second.spawn(NodeKind::Text("BBBB".into()), NodeStyle::default());
    assert_eq!(id, foreign);
    for tree in [&mut first, &mut second] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 200.0, 30.0)))
            .unwrap();
    }
    let mut cache = ahem();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&first, id, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert_eq!(cache.semantic_lines(&first, id).next().unwrap().0, 0..2);
    assert_eq!(
        cache.semantic_lines(&second, foreign).next().unwrap().0,
        0..4
    );
    assert!(first.remove_subtree(id));
    assert_eq!(cache.semantic_lines(&first, id).count(), 0);
    extract_draw_list(
        &second,
        foreign,
        &mut cache,
        &mut paint_cache,
        1.0,
        &mut list,
    );
    assert_eq!(
        cache.semantic_lines(&second, foreign).next().unwrap().0,
        0..4
    );
}

#[test]
fn custom_material_vertex_count_survives_payload_and_material_updates() {
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::custom(MaterialId(1)), NodeStyle::default());
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::CustomMaterial {
            vertex_count: 4,
            ..
        }]
    ));
    tree.node_mut(id)
        .and_then(|mut node| node.set_custom_vertex_count(48))
        .unwrap();
    tree.node_mut(id)
        .and_then(|mut node| node.set_material_parameters(Some(&[3, 2, 1])))
        .unwrap();
    assert!(
        tree.node_mut(id)
            .is_ok_and(|mut node| node.apply_property("material", &2_i32.into()))
    );
    extract_draw_list(&tree, id, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::CustomMaterial {
            material: MaterialId(2),
            vertex_count: 48,
            payload,
            ..
        }] if list.material_payload(*payload) == Some(&[3, 2, 1])
    ));
    tree.node_mut(id)
        .and_then(|mut node| node.set_material_parameters(None))
        .unwrap();
    tree.node_mut(id)
        .and_then(|mut node| node.set_custom_vertex_count(0))
        .unwrap();
    extract_draw_list(&tree, id, &mut text, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::CustomMaterial {
            vertex_count: 0,
            payload,
            ..
        }] if list.material_payload(*payload) == Some(&[])
    ));
}

#[test]
fn paints_visible_siblings_in_z_order_with_balanced_child_clips() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
        }),
    );
    let all = Rect::new(0.0, 0.0, 80.0, 60.0);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(all))
        .unwrap();
    let nine_slice = NineSliceInsets::all(3.0);
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(1),
            uv: UvRect::FULL,
            nine_slice: Some(nine_slice),
        },
        NodeStyle::default().with(|style| {
            style.z_index = 1;
            style.opacity = 0.5;
        }),
    );
    let viewport = tree.spawn(
        NodeKind::viewport(Some(TextureId(2)), UvRect::FULL, true),
        NodeStyle::default(),
    );
    let custom = tree.spawn(NodeKind::custom(MaterialId(3)), NodeStyle::default());
    tree.node_mut(custom)
        .and_then(|mut node| node.set_material_parameters(Some(&[1, 2, 3])))
        .unwrap();
    let hidden = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.display = Display::None;
        }),
    );
    let hidden_child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = Color::WHITE;
        }),
    );
    tree.append_child(hidden, hidden_child).unwrap();
    tree.node_mut(hidden_child)
        .and_then(|mut node| node.set_bounds(all))
        .unwrap();
    for node in [sprite, viewport, hidden, custom] {
        tree.append_child(root, node).unwrap();
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(all))
            .unwrap();
    }
    let mut cache = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(list.is_balanced());
    assert!(matches!(list.commands(), [
        DrawCmd::PushClip(ClipShape::Box(bounds)),
        DrawCmd::ExternalTexture { texture: TextureId(2), .. },
        DrawCmd::CustomMaterial { material: MaterialId(3), payload, .. },
        DrawCmd::Sprite { paint: Some(paint), tint, .. },
        DrawCmd::PopClip
    ] if bounds.bounds == all && list.texture_paint(*paint).and_then(|record| record.nine_slice) == Some(nine_slice) && tint.a == 0.5 && list.material_payload(*payload) == Some(&[1, 2, 3])));
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), Some(sprite));

    tree.node_mut(sprite)
        .and_then(|mut node| node.edit_style(|style| style.z_index = -1))
        .unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.edit_style(|style| style.clip_children = false))
        .unwrap();
    assert!(tree.remove_subtree(viewport));
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [DrawCmd::Sprite { .. }, DrawCmd::CustomMaterial { .. }]
    ));
    assert_eq!(tree.hit_test(root, [10.0, 10.0]), Some(custom));
}

#[test]
fn pending_textures_and_materials_keep_the_fallback_and_accept_ready_handles() {
    for (pending, ready) in [
        (
            NodeKind::Sprite {
                texture: TextureId(0),
                uv: UvRect::FULL,
                nine_slice: None,
            },
            NodeKind::Sprite {
                texture: TextureId(1),
                uv: UvRect::FULL,
                nine_slice: None,
            },
        ),
        (
            NodeKind::viewport(None, UvRect::FULL, true),
            NodeKind::viewport(Some(TextureId(1)), UvRect::FULL, true),
        ),
        (
            NodeKind::custom(MaterialId(0)),
            NodeKind::custom(MaterialId(1)),
        ),
    ] {
        let mut tree = UiTree::new();
        let node = tree.spawn(
            pending,
            NodeStyle::default().with(|style| {
                style.background = Color::WHITE;
            }),
        );
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 40.0, 30.0))
            .unwrap();
        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::new();
        let mut list = DrawList::new();
        extract_draw_list(&tree, node, &mut text, &mut paint, 1.0, &mut list);
        assert!(matches!(
            list.commands(),
            [DrawCmd::SdfQuad {
                fill: Color::WHITE,
                ..
            }]
        ));
        tree.node_mut(node).unwrap().set_kind(ready).unwrap();
        extract_draw_list(&tree, node, &mut text, &mut paint, 1.0, &mut list);
        assert!(matches!(
            list.commands(),
            [
                DrawCmd::SdfQuad { .. },
                DrawCmd::Sprite {
                    texture: TextureId(1),
                    ..
                } | DrawCmd::ExternalTexture {
                    texture: TextureId(1),
                    ..
                } | DrawCmd::CustomMaterial {
                    material: MaterialId(1),
                    ..
                }
            ]
        ));
    }
}

#[test]
fn translates_cached_glyph_origins_after_a_local_bounds_change() {
    let mut tree = UiTree::new();
    let text = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.background = Color::WHITE;
        }),
    );
    tree.node_mut(text)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 15.0, 50.0, 24.0)))
        .unwrap();
    let mut cache = ahem();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, text, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::SdfQuad { .. },
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { count: 1, .. },
                ..
            }
        ]
    ));
    let glyph = list.glyphs()[0];
    assert_eq!(glyph.x, 10.0);
    assert!(glyph.y > 15.0);
    let capacities = list.capacities();
    tree.node_mut(text)
        .and_then(|mut node| node.set_bounds(Rect::new(25.0, 22.0, 50.0, 24.0)))
        .unwrap();
    extract_draw_list(&tree, text, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert_eq!(list.glyphs()[0].key, glyph.key);
    assert_eq!(list.glyphs()[0].x, glyph.x + 15.0);
    assert_eq!(list.glyphs()[0].y, glyph.y + 7.0);
    assert_eq!(list.capacities(), capacities);
}

#[test]
fn opacity_groups_reconcile_through_cached_scopes_and_restore_siblings() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.background = Color::WHITE;
        }),
    );
    let branch = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.clip_children = true;
            style.background = Color::WHITE;
            style.border_color = Color::BLACK;
            style.border_width = 1.0;
        }),
    );
    let glyph = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
        }),
    );
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(1),
            uv: UvRect::FULL,
            nine_slice: None,
        },
        NodeStyle::default(),
    );
    let viewport = tree.spawn(
        NodeKind::viewport(Some(TextureId(2)), UvRect::FULL, false),
        NodeStyle::default().with(|style| {
            style.opacity = f32::INFINITY;
        }),
    );
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, glyph).unwrap();
    tree.append_child(branch, sprite).unwrap();
    tree.append_child(root, viewport).unwrap();
    let rect = Rect::new(0.0, 0.0, 64.0, 32.0);
    for node in [root, branch] {
        tree.node_mut(node)
            .and_then(|mut node| node.set_bounds(rect))
            .unwrap();
    }
    tree.node_mut(glyph)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 24.0, 24.0)))
        .unwrap();
    tree.node_mut(sprite)
        .and_then(|mut node| node.set_bounds(Rect::new(32.0, 0.0, 16.0, 16.0)))
        .unwrap();
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_bounds(Rect::new(96.0, 0.0, 24.0, 24.0)))
        .unwrap();
    let mut cache = ahem();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(
        matches!(list.commands(), [
        DrawCmd::PushLayer { opacity: 0.5, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 1.0, .. },
        DrawCmd::PushLayer { opacity: 0.5, .. },
        DrawCmd::SdfQuad { fill: Color::WHITE, paint: Some(paint), opacity: 1.0, .. },
        DrawCmd::PushClip(ClipShape::Box(clip)),
        DrawCmd::GlyphRun { color, .. },
        DrawCmd::Sprite { tint: sprite_tint, .. },
        DrawCmd::PopClip,
        DrawCmd::PopLayer,
        DrawCmd::ExternalTexture { tint, .. },
        DrawCmd::PopLayer,
    ] if list.quad_paint(*paint).is_some_and(|record| record.border_color == Color::BLACK) && clip.bounds == rect && color.a == 0.5 && sprite_tint.a == 1.0 && tint.a == 1.0),
        "{:?}",
        list.commands()
    );
    let commands = list.commands().to_vec();
    let capacity = list.capacities().0;

    tree.clear_dirty();
    assert!(
        tree.node_mut(branch)
            .is_ok_and(|mut node| node.apply_property("opacity", &UiValue::F64(0.0)))
    );
    assert_eq!(tree.dirty_flags(branch), DirtyFlags::PAINT);
    let mut style = tree.style(branch).unwrap();
    for opacity in [0.0, f32::NAN, -1.0] {
        style.opacity = opacity;
        tree.node_mut(branch)
            .and_then(|mut node| node.set_style(style.clone()))
            .unwrap();
        extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
        assert!(list.is_balanced());
        assert!(list.glyphs().is_empty());
        assert!(matches!(list.commands(), [
            DrawCmd::SdfQuad { fill: Color::WHITE, opacity: 0.5, .. },
            DrawCmd::ExternalTexture { tint, .. },
        ] if tint.a == 0.5));
    }

    assert!(
        tree.node_mut(branch)
            .is_ok_and(|mut node| node.apply_property("opacity", &UiValue::F64(0.5)))
    );
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert_eq!(list.commands(), commands);
    assert_eq!(list.capacities().0, capacity);
}

#[test]
fn overflow_modes_update_cached_paint_clips_and_hit_testing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(30.0);
            style.height = Length::Px(30.0);
        }),
    );
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(25.0);
            style.height = Length::Px(15.0);
            style.position = Position::Absolute;
            style.inset = EdgeInsets {
                left: Some(Length::Px(20.0)),
                ..Default::default()
            };
            style.background = Color::WHITE;
        }),
    );
    tree.append_child(root, child).unwrap();
    let view = ViewportMetrics::new([100.0, 100.0]);
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut cache = TextLayoutCache::new();
    for overflow in [
        Overflow::Visible,
        Overflow::Scroll,
        Overflow::Hidden,
        Overflow::Clip,
        Overflow::Visible,
    ] {
        let mut style = tree.style(root).unwrap();
        (style.overflow_x, style.overflow_y) = (overflow, overflow);
        tree.node_mut(root)
            .and_then(|mut node| node.set_style(style))
            .unwrap();
        tree.layout(LayoutPass::new(view));
        extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
        assert_eq!(tree.hit_test(root, [24.0, 5.0]), Some(child));
        if overflow == Overflow::Visible {
            assert_eq!(tree.hit_test(root, [40.0, 5.0]), Some(child));
            assert!(matches!(list.commands(), [DrawCmd::SdfQuad { .. }]));
        } else {
            assert_eq!(tree.hit_test(root, [40.0, 5.0]), None);
            assert!(matches!(list.commands(), [
                DrawCmd::PushClip(ClipShape::Box(bounds)), DrawCmd::SdfQuad { .. }, DrawCmd::PopClip,
            ] if Some(bounds.bounds) == tree.bounds(root)));
        }
    }

    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("clip-children", &UiValue::Bool(true)))
    );
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::default()))
        .unwrap();
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(list.commands().is_empty());
    assert_eq!(tree.hit_test(root, [24.0, 5.0]), None);
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("clip-children", &UiValue::Bool(false)))
    );
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(matches!(list.commands(), [DrawCmd::SdfQuad { .. }]));
    assert_eq!(tree.hit_test(root, [24.0, 5.0]), Some(child));
}

#[test]
fn clipped_scroll_view_culls_rows_and_keeps_visible_overflow() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(160.0);
            style.height = Length::Px(80.0);
            style.flex_direction = FlexDirection::Column;
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let rows: Vec<_> = (0..10_000)
        .map(|index| {
            let kind = if index == 90 {
                NodeKind::Text("Offscreen".into())
            } else {
                NodeKind::Box
            };
            let row = tree.spawn(
                kind,
                NodeStyle::default().with(|style| {
                    style.height = Length::Px(20.0);
                    style.flex_shrink = 0.0;
                    style.clip_children = index == 50;
                    style.background = Color::WHITE;
                }),
            );
            tree.append_child(root, row).unwrap();
            row
        })
        .collect();
    let additions = [
        (rows[50], 4.0, None, 0.0),
        (rows[51], 8.0, None, 0.0),
        (root, 84.0, Some((2.0, false)), 0.0),
        (root, 82.0, None, 3.0),
        (root, 88.0, Some((3.0, true)), 0.0),
    ];
    let badges = additions.map(|(parent, y, shadow, border_width)| {
        let id = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.position = Position::Absolute;
                style.background = Color::BLACK;
                style.decoration = shadow.map(|(blur, inset)| QuadDecoration {
                    shadows: smallvec::smallvec![BoxShadow {
                        blur,
                        inset,
                        color: Color::BLACK,
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                style.border_width = border_width;
                style.border_color = Color::BLACK;
            }),
        );
        tree.append_child(parent, id).unwrap();
        (id, y)
    });
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 80.0])));
    for (id, y) in badges {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(8.0, y, 10.0, 10.0)))
            .unwrap();
    }

    let mut cache = ahem();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    for (scroll, expected) in [
        (0.0, &[0.0, 20.0, 40.0, 60.0, 8.0, 84.0, 82.0][..]),
        (200.0, &[200.0, 220.0, 240.0, 260.0][..]),
        (1_800.0, &[1_800.0, 1_820.0, 1_840.0, 1_860.0][..]),
        (2_000.0, &[2_000.0, 2_020.0, 2_040.0, 2_060.0][..]),
    ] {
        let delta = scroll - tree.scroll_offset(root)[1];
        if delta != 0.0 {
            let _ = tree.dispatch(
                root,
                InputEvent::Wheel {
                    id: PointerId::Mouse,
                    delta: [0.0, delta],
                    modifiers: Default::default(),
                    point: [5.0, 5.0],
                },
                Default::default(),
            );
        }
        assert_eq!(tree.scroll_offset(root), [0.0, scroll]);
        extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
        assert!(list.is_balanced());
        let painted: Vec<_> = list
            .commands()
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::SdfQuad { bounds, .. } => Some(bounds.y),
                _ => None,
            })
            .collect();
        assert_eq!(painted, expected);
        assert_eq!(list.glyphs().len(), if scroll == 1_800.0 { 9 } else { 0 });
    }
}

#[test]
fn clipped_branches_preserve_visible_glyph_overflow_and_focused_editor_geometry() {
    let mut tree = UiTree::new();
    let clip = NodeStyle::default().with(|style| {
        style.clip_children = true;
    });
    let root = tree.spawn(NodeKind::Box, clip.clone());
    let hidden = tree.spawn(NodeKind::Box, clip);
    let label = tree.spawn(
        NodeKind::Text("AAA\nAA".into()),
        NodeStyle::default().with(|style| {
            style.background = Color::WHITE;
        }),
    );
    let editor = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.node_mut(label)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| {
                style.wrap = false;
            })))
        })
        .unwrap();
    tree.append_child(root, label).unwrap();
    tree.append_child(root, hidden).unwrap();
    tree.append_child(hidden, editor).unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 80.0)))
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| node.set_bounds(Rect::new(-32.0, 0.0, 16.0, 20.0)))
        .unwrap();
    tree.node_mut(hidden)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 90.0, 60.0, 40.0)))
        .unwrap();
    tree.node_mut(editor)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 90.0, 60.0, 40.0)))
        .unwrap();
    tree.set_text_input(
        editor,
        Some(fret_core::text::TextEditConfig::default().with(|config| config.multiline = true)),
    );
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("\nA".into()),
        Default::default(),
    );
    let mut cache = ahem();
    let range = fret_core::Utf16Range::new(2, 3);
    let before = tree
        .bounds_for_range_utf16(editor, range, &mut cache)
        .unwrap();
    assert!(before.y > 90.0);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushClip(_),
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { count: 5, .. },
                ..
            },
            DrawCmd::PopClip
        ]
    ));
    assert!(list.glyphs().iter().any(|glyph| glyph.x >= 0.0));
    assert_eq!(
        tree.bounds_for_range_utf16(editor, range, &mut cache),
        Some(before)
    );
}

#[test]
fn a_clipped_focused_read_only_editor_refreshes_selection_geometry() {
    use fret_core::semantics::{SemanticsFlags, SemanticsNode};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
        }),
    );
    let editor = tree.spawn(
        NodeKind::Text("AB".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.append_child(root, editor).unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 80.0)))
        .unwrap();
    tree.node_mut(editor)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 200.0, 60.0, 30.0)))
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.node_mut(editor)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::READ_ONLY;
            })))
        })
        .unwrap();
    tree.set_focus(Some(editor));
    let mut cache = ahem();
    let range = fret_core::Utf16Range::new(0, 1);
    let old = tree
        .bounds_for_range_utf16(editor, range, &mut cache)
        .unwrap();
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.glyphs().is_empty());
    tree.node_mut(editor)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 240.0, 60.0, 30.0)))
        .unwrap();
    assert_eq!(
        tree.bounds_for_range_utf16(editor, range, &mut cache),
        Some(old.translated([0.0, 40.0]))
    );
}

#[test]
fn a_narrow_clip_survives_a_large_scroll_translation() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(8.0);
            style.height = Length::Px(1.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }),
    );
    let y = 16_777_216.0;
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(8.0);
            style.height = Length::Px(2.0);
            style.position = Position::Absolute;
            style.inset = EdgeInsets {
                top: Length::Px(y),
                ..Default::default()
            };
            style.background = Color::WHITE;
        }),
    );
    tree.append_child(root, child).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([8.0, 1.0])));
    let _ = tree.dispatch(
        root,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            delta: [0.0, y],
            modifiers: Default::default(),
            point: [0.5, 0.5],
        },
        Default::default(),
    );
    assert_eq!(tree.scroll_offset(root), [0.0, y]);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
        list.commands(),
        [
            DrawCmd::PushClip(_),
            DrawCmd::PushTransform(_),
            DrawCmd::SdfQuad { .. },
            DrawCmd::PopTransform,
            DrawCmd::PopClip
        ]
    ));
}

#[test]
fn transformed_clips_layers_and_opacity_share_the_paint_order() {
    use fret_core::Transform2d;
    use fret_core::behaviors::{Layer, LayerKind};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
            style.clip_children = true;
        }),
    );
    let panel = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.clip_children = true;
            style.decoration = Some(QuadDecoration {
                shadows: smallvec::smallvec![BoxShadow {
                    blur: 2.0,
                    color: Color::BLACK,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }),
    );
    let effect = tree.spawn(
        NodeKind::custom(MaterialId(9)),
        NodeStyle::default().with(|style| {
            style.opacity = 0.5;
        }),
    );
    let overlay = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = Color::WHITE;
        }),
    );
    for child in [panel, overlay] {
        tree.append_child(root, child).unwrap();
    }
    tree.append_child(panel, effect).unwrap();
    for id in [root, overlay] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0)))
            .unwrap();
    }
    tree.node_mut(panel)
        .and_then(|mut node| node.set_bounds(Rect::new(-100.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(effect)
        .and_then(|mut node| node.set_bounds(Rect::new(-90.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(panel)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [200.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    tree.open_layer(root, Layer::new(overlay, LayerKind::Persistent))
        .unwrap();
    let mut cache = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert!(list.is_balanced());
    assert!(
        matches!(
            list.commands(),
            [
                DrawCmd::PushClip(_),
                DrawCmd::PushTransform(_),
                DrawCmd::PushLayer { opacity: 0.5, .. },
                DrawCmd::SdfQuad {
                    paint: Some(paint),
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PushClip(_),
                DrawCmd::CustomMaterial {
                    vertex_count: 4,
                    opacity: 0.5,
                    ..
                },
                DrawCmd::PopClip,
                DrawCmd::PopLayer,
                DrawCmd::PopTransform,
                DrawCmd::PopClip,
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
            ] if quad_shadows(&list, *paint).first().is_some_and(|shadow| shadow.blur == 2.0)
        ),
        "{:?}",
        list.commands()
    );
    let with_overlay = list.commands().to_vec();
    assert_eq!(tree.hit_test(root, [115.0, 5.0]), Some(overlay));
    assert!(tree.close_layer(overlay));
    assert_eq!(tree.hit_test(root, [115.0, 5.0]), Some(effect));
    assert_ne!(tree.hit_test(root, [125.0, 5.0]), Some(effect));
    extract_draw_list(&tree, root, &mut cache, &mut paint_cache, 1.0, &mut list);
    assert_eq!(list.commands(), &with_overlay[..with_overlay.len() - 1]);
}

#[test]
fn visible_boxes_and_persistent_layers_blur_without_duplicating_a_modal_backdrop() {
    use fret_core::behaviors::{Layer, LayerKind};
    let mut tree = UiTree::new();
    let style = NodeStyle::default().with(|style| {
        style.background = Color::WHITE;
        style.backdrop_blur = 4.0;
    });
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let card = tree
        .spawn_child(surface, NodeKind::Box, style.clone())
        .unwrap();
    let dialog = tree.spawn(NodeKind::Box, style.clone());
    let persistent = tree.spawn(NodeKind::Box, style);
    let surface_bounds = Rect::new(0.0, 0.0, 180.0, 120.0);
    let card_bounds = Rect::new(5.0, 5.0, 80.0, 70.0);
    let persistent_bounds = Rect::new(100.0, 5.0, 60.0, 70.0);
    tree.node_mut(surface)
        .and_then(|mut node| node.set_bounds(surface_bounds))
        .unwrap();
    tree.node_mut(card)
        .and_then(|mut node| node.set_bounds(card_bounds))
        .unwrap();
    tree.node_mut(persistent)
        .and_then(|mut node| node.set_bounds(persistent_bounds))
        .unwrap();
    tree.open_layer(surface, Layer::new(persistent, LayerKind::Persistent))
        .unwrap();
    tree.node_mut(dialog)
        .and_then(|mut node| node.set_bounds(Rect::new(38.0, 24.0, 100.0, 70.0)))
        .unwrap();
    tree.open_layer(
        surface,
        Layer::new(dialog, LayerKind::Modal).with(|layer| {
            layer.backdrop_blur = 6.0;
        }),
    )
    .unwrap();
    tree.spawn_child(
        surface,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.backdrop_blur = 10.0;
            style.display = Display::None;
        }),
    )
    .unwrap();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    extract_draw_list(
        &tree,
        surface,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(
        list.commands()
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::BackdropBlur { bounds, radius, .. } => Some((*bounds, *radius)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [
            (card_bounds, 4.0),
            (surface_bounds, 6.0),
            (persistent_bounds, 4.0)
        ]
    );
    assert!(matches!(
        list.commands()[..2],
        [DrawCmd::BackdropBlur { .. }, DrawCmd::SdfQuad { .. }]
    ));
}
