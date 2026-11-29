use std::sync::Arc;

use font_test_data::AHEM;
use fret_core::layout::{
    Display, EdgeInsets, Length, Overflow, Position, Size, ViewportMetrics, layout_tree,
};
use fret_core::paint::extract_draw_list;
use fret_core::text::{Blob, GenericFamily, TextLayoutCache};
use fret_core::{DirtyFlags, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::{Color, DrawCmd, DrawList, MaterialId, NineSliceInsets, Rect, TextureId, UvRect};

#[test]
fn paints_visible_siblings_in_z_order_with_balanced_child_clips() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            clip_children: true,
            ..Default::default()
        },
    );
    let all = Rect::new(0.0, 0.0, 80.0, 60.0);
    tree.set_bounds(root, all);
    let nine_slice = NineSliceInsets::all(3.0);
    let sprite = tree.spawn(
        NodeKind::Sprite {
            texture: TextureId(1),
            uv: UvRect::FULL,
            nine_slice: Some(nine_slice),
        },
        NodeStyle {
            z_index: 1,
            opacity: 0.5,
            ..Default::default()
        },
    );
    let viewport = tree.spawn(
        NodeKind::Viewport {
            texture: TextureId(2),
            uv: fret_render::UvRect::FULL,
            interactive: true,
        },
        NodeStyle::default(),
    );
    let custom = tree.spawn(
        NodeKind::Custom {
            material: MaterialId(3),
        },
        NodeStyle::default(),
    );
    tree.set_material_parameters(custom, &[1, 2, 3]).unwrap();
    let hidden = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            display: Display::None,
            ..Default::default()
        },
    );
    let hidden_child = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            background: Color::WHITE,
            ..Default::default()
        },
    );
    tree.append_child(hidden, hidden_child).unwrap();
    tree.set_bounds(hidden_child, all);
    for node in [sprite, viewport, hidden, custom] {
        tree.append_child(root, node).unwrap();
        tree.set_bounds(node, all);
    }
    let mut cache = TextLayoutCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(list.is_balanced());
    assert!(matches!(list.commands.as_slice(), [
        DrawCmd::PushClip(bounds),
        DrawCmd::ExternalTexture { texture: TextureId(2), .. },
        DrawCmd::CustomMaterial { material: MaterialId(3), uniform_len: 3, uniform_bytes, .. },
        DrawCmd::Sprite { nine_slice: Some(slices), tint, .. },
        DrawCmd::PopClip
    ] if *bounds == all && *slices == nine_slice && tint.a == 0.5 && uniform_bytes[..3] == [1, 2, 3]));
    assert_eq!(tree.hit_test(root, 10.0, 10.0), Some(sprite));

    tree.style_mut(sprite).unwrap().z_index = -1;
    tree.style_mut(root).unwrap().clip_children = false;
    assert!(tree.remove_subtree(viewport));
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(matches!(
        list.commands.as_slice(),
        [DrawCmd::Sprite { .. }, DrawCmd::CustomMaterial { .. }]
    ));
    assert_eq!(tree.hit_test(root, 10.0, 10.0), Some(custom));
}

#[test]
fn translates_cached_glyph_origins_after_a_local_bounds_change() {
    let mut tree = UiTree::new();
    let text = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle {
            background: Color::WHITE,
            ..Default::default()
        },
    );
    tree.set_bounds(text, Rect::new(10.0, 15.0, 50.0, 24.0));
    let mut cache = TextLayoutCache::new();
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    let mut list = DrawList::new();
    extract_draw_list(&tree, text, &mut cache, 1.0, &mut list);
    assert!(matches!(
        list.commands.as_slice(),
        [
            DrawCmd::SdfQuad { .. },
            DrawCmd::GlyphRun { glyph_count: 1, .. }
        ]
    ));
    let glyph = list.glyphs[0];
    assert_eq!(glyph.x, 10.0);
    assert!(glyph.y > 15.0);
    let capacities = (list.commands.capacity(), list.glyphs.capacity());
    tree.set_bounds(text, Rect::new(25.0, 22.0, 50.0, 24.0));
    extract_draw_list(&tree, text, &mut cache, 1.0, &mut list);
    assert_eq!(list.glyphs[0].key, glyph.key);
    assert_eq!(list.glyphs[0].x, glyph.x + 15.0);
    assert_eq!(list.glyphs[0].y, glyph.y + 7.0);
    assert_eq!(
        (list.commands.capacity(), list.glyphs.capacity()),
        capacities
    );
}

#[test]
fn opacity_compounds_through_cached_scopes_and_restores_siblings() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            opacity: 0.5,
            background: Color::WHITE,
            ..Default::default()
        },
    );
    let branch = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            opacity: 0.5,
            clip_children: true,
            background: Color::WHITE,
            border_color: Color::BLACK,
            border_width: 1.0,
            ..Default::default()
        },
    );
    let glyph = tree.spawn(
        NodeKind::Text("A".into()),
        NodeStyle {
            opacity: 0.5,
            ..Default::default()
        },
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
        NodeKind::Viewport {
            texture: TextureId(2),
            uv: fret_render::UvRect::FULL,
            interactive: false,
        },
        NodeStyle {
            opacity: f32::INFINITY,
            ..Default::default()
        },
    );
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, glyph).unwrap();
    tree.append_child(branch, sprite).unwrap();
    tree.append_child(root, viewport).unwrap();
    let rect = Rect::new(0.0, 0.0, 64.0, 32.0);
    for node in [root, branch, glyph, sprite, viewport] {
        tree.set_bounds(node, rect);
    }
    let mut cache = TextLayoutCache::new();
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(matches!(list.commands.as_slice(), [
        DrawCmd::SdfQuad { fill: root_fill, .. },
        DrawCmd::SdfQuad { fill, border_color, .. },
        DrawCmd::PushClip(clip),
        DrawCmd::GlyphRun { color, .. },
        DrawCmd::Sprite { tint: sprite_tint, .. },
        DrawCmd::PopClip,
        DrawCmd::ExternalTexture { tint, .. },
    ] if root_fill.a == 0.5 && fill.a == 0.25 && border_color.a == 0.25 && *clip == rect
        && color.a == 0.125 && sprite_tint.a == 0.25 && tint.a == 0.5));
    let commands = list.commands.clone();
    let capacity = list.commands.capacity();

    tree.clear_dirty();
    assert!(tree.apply_property(branch, "opacity", &UiValue::F64(0.0)));
    assert_eq!(tree.dirty_flags(branch), DirtyFlags::PAINT);
    let mut style = tree.style(branch).unwrap().clone();
    for opacity in [0.0, f32::NAN, -1.0] {
        style.opacity = opacity;
        tree.set_style(branch, style.clone()).unwrap();
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
        assert!(list.is_balanced());
        assert!(list.glyphs.is_empty());
        assert_eq!(list.commands, [commands[0].clone(), commands[6].clone()]);
    }

    assert!(tree.apply_property(branch, "opacity", &UiValue::F64(0.5)));
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert_eq!(list.commands, commands);
    assert_eq!(list.commands.capacity(), capacity);
}

#[test]
fn overflow_modes_update_cached_paint_clips_and_hit_testing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(30.0),
            height: Length::Px(30.0),
            ..Default::default()
        },
    );
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(25.0),
            height: Length::Px(15.0),
            position: Position::Absolute,
            inset: EdgeInsets {
                left: Some(Length::Px(20.0)),
                ..Default::default()
            },
            background: Color::WHITE,
            ..Default::default()
        },
    );
    tree.append_child(root, child).unwrap();
    let view = ViewportMetrics::new((100.0, 100.0));
    let mut list = DrawList::new();
    let mut cache = TextLayoutCache::new();
    for overflow in [
        Overflow::Visible,
        Overflow::Scroll,
        Overflow::Hidden,
        Overflow::Clip,
        Overflow::Visible,
    ] {
        let mut style = tree.style(root).unwrap().clone();
        style.overflow = overflow;
        tree.set_style(root, style).unwrap();
        layout_tree(&mut tree, view, |_, _, _, _, _| Size::ZERO);
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
        assert_eq!(tree.hit_test(root, 24.0, 5.0), Some(child));
        if overflow == Overflow::Visible {
            assert_eq!(tree.hit_test(root, 40.0, 5.0), Some(child));
            assert!(matches!(
                list.commands.as_slice(),
                [DrawCmd::SdfQuad { .. }]
            ));
        } else {
            assert_eq!(tree.hit_test(root, 40.0, 5.0), None);
            assert!(matches!(list.commands.as_slice(), [
                DrawCmd::PushClip(bounds), DrawCmd::SdfQuad { .. }, DrawCmd::PopClip,
            ] if Some(*bounds) == tree.bounds(root)));
        }
    }

    assert!(tree.apply_property(root, "clip-children", &UiValue::Bool(true)));
    tree.set_bounds(root, Rect::default());
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(list.commands.is_empty());
    assert_eq!(tree.hit_test(root, 24.0, 5.0), None);
    assert!(tree.apply_property(root, "clip-children", &UiValue::Bool(false)));
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(matches!(
        list.commands.as_slice(),
        [DrawCmd::SdfQuad { .. }]
    ));
    assert_eq!(tree.hit_test(root, 24.0, 5.0), Some(child));
}

#[test]
fn transformed_clips_layers_and_opacity_share_the_paint_order() {
    use fret_core::Transform2d;
    use fret_core::behaviors::{Layer, LayerKind};

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            opacity: 0.5,
            ..Default::default()
        },
    );
    let panel = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            clip_children: true,
            shadow_blur: 2.0,
            ..Default::default()
        },
    );
    let effect = tree.spawn(
        NodeKind::Custom {
            material: MaterialId(9),
        },
        NodeStyle {
            opacity: 0.5,
            ..Default::default()
        },
    );
    let bad_shadow = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            shadow_blur: f32::INFINITY,
            pointer_events: fret_core::PointerEvents::None,
            ..Default::default()
        },
    );
    let overlay = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            background: Color::WHITE,
            ..Default::default()
        },
    );
    for child in [panel, bad_shadow, overlay] {
        tree.append_child(root, child).unwrap();
    }
    tree.append_child(panel, effect).unwrap();
    for id in [root, bad_shadow, overlay] {
        tree.set_bounds(id, Rect::new(0.0, 0.0, 200.0, 100.0));
    }
    tree.set_bounds(panel, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_bounds(effect, Rect::new(10.0, 0.0, 20.0, 20.0));
    tree.set_transform(
        panel,
        Transform2d {
            translate: [100.0, 0.0],
            ..Default::default()
        },
    )
    .unwrap();
    tree.open_layer(Layer {
        root: overlay,
        kind: LayerKind::Persistent,
        light_dismiss: false,
        block_shortcuts: false,
        hide_on_close: false,
    })
    .unwrap();
    let mut cache = TextLayoutCache::new();
    let mut list = DrawList::new();
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert!(list.is_balanced());
    assert!(matches!(
        list.commands.as_slice(),
        [
            DrawCmd::PushTransform(_),
            DrawCmd::SdfQuad {
                shadow_blur: 2.0,
                opacity: 0.5,
                ..
            },
            DrawCmd::PushClip(_),
            DrawCmd::CustomMaterial {
                vertex_count: 4,
                opacity: 0.25,
                ..
            },
            DrawCmd::PopClip,
            DrawCmd::PopTransform,
            DrawCmd::SdfQuad {
                fill: Color::WHITE,
                opacity: 1.0,
                ..
            },
        ]
    ));
    assert_eq!(tree.hit_test(root, 115.0, 5.0), Some(overlay));
    assert!(tree.close_layer(overlay));
    assert_eq!(tree.hit_test(root, 115.0, 5.0), Some(effect));
    assert_ne!(tree.hit_test(root, 125.0, 5.0), Some(effect));
    extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
    assert_eq!(list.commands.len(), 6);
}
