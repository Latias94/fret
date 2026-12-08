use std::sync::Arc;

use font_test_data::{AHEM, AMSTELVAR_AVAR2_A, NOTOSERIFTC_AUTOHINT_METRICS};
use fret_core::{
    DirtyFlags, FocusMode, HoldAction, MirrorPolicy, NodeId, NodeKind, NodeStyle, RichToken,
    RichTokenVisual, TextModifierRange, TextModifierUnit, UiTree,
    behaviors::{Layer, LayerKind, Placement, PlacementTarget},
    layout::{LayoutPass, Length, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{RichText, TextDirection, TextEffect, TextLayoutCache, TextSpan, TextStyle},
};
use fret_render::{Color, DrawCmd, DrawList, GlyphModulation, TextureId, UvRect};

#[test]
fn per_glyph_effects_paint_one_run_without_reshaping() {
    for effect in [
        TextEffect::Rainbow {
            speed: 1.0,
            frequency: 0.2,
        },
        TextEffect::Fade {
            speed: 24.0,
            span_chars: 2.0,
        },
        TextEffect::Wave {
            amplitude: 2.0,
            frequency: 0.2,
            speed: 1.0,
        },
        TextEffect::Shake {
            amplitude: 2.0,
            frequency: 0.2,
            speed: 1.0,
        },
        TextEffect::Jitter {
            amplitude: 2.0,
            rate_hz: 24.0,
        },
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Text("ABCDE".into()), NodeStyle::default());
        tree.node_mut(root)
            .unwrap()
            .set_text_style(Some(TextStyle::default().with(|style| {
                style.text_effect = Some(effect);
            })))
            .unwrap();
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(AHEM);
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 96.0])).with_text(&mut text, 1.0));
        let mut draw = DrawList::new();
        let mut paint = PaintCache::new();
        assert!(tree.tick_animations(0.125));
        extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draw);
        let initial = draw.fingerprint();
        text.track_reshapes(8);
        assert!(tree.tick_animations(0.0625));
        let allocation = allocation_counter::measure(|| {
            extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draw);
        });
        assert_eq!(allocation.bytes_total, 0, "{effect:?}");
        assert_eq!(text.drain_reshapes().0.count(), 0);
        assert_eq!(draw.glyphs().len(), 5);
        assert_ne!(draw.fingerprint(), initial, "{effect:?}");
        assert_eq!(
            draw.commands()
                .iter()
                .filter(|command| matches!(command, DrawCmd::GlyphRun { .. }))
                .count(),
            1,
            "{effect:?}"
        );
    }
}

fn alphas(draw: &DrawList) -> Vec<f32> {
    let [DrawCmd::GlyphRun { source, .. }] = draw.commands() else {
        panic!("expected one batched run: {:?}", draw.commands());
    };
    draw.glyph_modulations(*source).map_or_else(
        || vec![1.0; draw.glyphs().len()],
        |values| values.iter().map(|value| value.color_scale[3]).collect(),
    )
}

#[test]
fn scrubbed_line_modifier_reuses_wrapped_geometry_and_draw_capacity() {
    let mut tree = UiTree::new();
    let id = tree.spawn(
        NodeKind::Text("AA BB".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
        }),
    );
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(AHEM);
    let mut modifier = TextModifierRange {
        start: 0.0,
        end: 1.0,
        falloff: 0.2,
        progress: 0.5,
        unit: TextModifierUnit::Line,
    };
    assert!(tree.set_text_modifier_range(id, Some(modifier)));
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 96.0])).with_text(&mut text, 1.0));
    let original = tree.bounds(id).unwrap();
    let mut draw = DrawList::new();
    let mut paint = PaintCache::new();
    extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
    let samples = alphas(&draw);
    assert!(samples.len() >= 4);
    assert_eq!(samples[..2], [1.0; 2]);
    assert_eq!(samples[samples.len() - 2..], [0.0; 2]);
    assert!(!tree.has_active_animations());
    tree.clear_dirty();
    text.track_reshapes(8);
    let allocation = allocation_counter::measure(|| {
        for _ in 0..8 {
            modifier.progress = 1.0;
            assert!(tree.set_text_modifier_range(id, Some(modifier)));
            extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
            modifier.progress = 0.5;
            assert!(tree.set_text_modifier_range(id, Some(modifier)));
            extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
        }
    });
    assert_eq!(allocation.bytes_total, 0);
    assert_eq!(tree.dirty_flags(id), DirtyFlags::PAINT);
    assert_eq!(text.drain_reshapes().0.count(), 0);
    assert_eq!(tree.bounds(id), Some(original));
    assert_eq!(alphas(&draw), samples);
}

#[test]
fn long_char_and_word_modifiers_reuse_their_cached_units() {
    for unit in [TextModifierUnit::Char, TextModifierUnit::Word] {
        let mut tree = UiTree::new();
        let id = tree.spawn(
            NodeKind::Text("AA ".repeat(48).into()),
            NodeStyle::default(),
        );
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(AHEM);
        let mut modifier = TextModifierRange {
            start: 0.0,
            end: 1.0,
            falloff: 0.25,
            progress: 0.5,
            unit,
        };
        assert!(tree.set_text_modifier_range(id, Some(modifier)));
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([400.0, 400.0])).with_text(&mut text, 1.0),
        );
        let mut draw = DrawList::new();
        let mut paint = PaintCache::new();
        extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
        let initial = draw.fingerprint();
        text.track_reshapes(8);
        modifier.progress = 0.7;
        let allocation = allocation_counter::measure(|| {
            assert!(tree.set_text_modifier_range(id, Some(modifier)));
            extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
        });
        assert_eq!(allocation.bytes_total, 0, "{unit:?}");
        assert_eq!(text.drain_reshapes().0.count(), 0);
        assert_ne!(draw.fingerprint(), initial, "{unit:?}");
    }
}

#[test]
fn glyph_modulation_keeps_plain_glyph_slices_and_draw_abi() {
    let mut list = DrawList::new();
    let glyph = fret_render::PositionedGlyph {
        key: Default::default(),
        x: 2.0,
        y: 3.0,
    };
    let plain = list.append_glyphs_at(&[glyph], [0.0; 2]);
    assert_eq!(list.glyph_modulations(plain), None);
    let scale = GlyphModulation {
        color_scale: [0.2, 0.5, 1.0, 0.4],
    };
    let varied = list.append_modulated_glyphs_at(&[glyph, glyph], [3.0, 2.0], |ordinal| {
        if ordinal == 0 {
            ([1.0, 2.0], scale)
        } else {
            ([0.0; 2], GlyphModulation::IDENTITY)
        }
    });
    list.push_glyph_pass(varied, Color::WHITE, [0.0; 2], 0.0);
    assert_eq!(
        list.glyph_modulations(varied),
        Some([scale, GlyphModulation::IDENTITY].as_slice())
    );
    assert_eq!(
        list.glyph_modulations(plain),
        Some([GlyphModulation::IDENTITY].as_slice())
    );
    assert_eq!([list.glyphs()[1].x, list.glyphs()[1].y], [6.0, 7.0]);
    assert_eq!(list.clone().fingerprint(), list.fingerprint());
    list.clear();
    let clean = list.append_glyphs_at(&[glyph], [0.0; 2]);
    assert_eq!(list.glyph_modulations(clean), None);
}

#[test]
fn token_paint_hot_swap_does_not_change_layout_or_semantic_text() {
    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(AHEM);
    text.register_font_bytes(NOTOSERIFTC_AUTOHINT_METRICS);
    let mut rich = RichText {
        text: "文字 HUD ".into(),
        ..Default::default()
    };
    let mut alt = rich.text.to_string();
    RichToken::new(8, [20.0, 14.0], "A".into())
        .unwrap()
        .append(&mut rich, &mut alt);
    rich.text = smol_str::format_smolstr!("{} \u{2060}+\u{2060} ", rich.text);
    alt.push_str(" + ");
    RichToken::new(9, [20.0, 14.0], "B".into())
        .unwrap()
        .append(&mut rich, &mut alt);
    let id = tree.spawn(
        NodeKind::RichText(Arc::new(rich)),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(92.0);
        }),
    );
    tree.node_mut(id)
        .unwrap()
        .set_inline_text_alt(Some(alt.as_str().into()))
        .unwrap();
    let sprite = |texture| RichTokenVisual::Sprite {
        texture: TextureId(texture),
        uv: UvRect::FULL,
        tint: Color::WHITE,
        mirror: MirrorPolicy::None,
        hold: Some(HoldAction {
            texture: TextureId(21),
            uv: UvRect::FULL,
            tint: Color::WHITE,
            progress: 0.5,
        }),
    };
    assert!(tree.set_rich_token_visual(id, 8, sprite(11)));
    assert!(tree.set_rich_token_visual(
        id,
        9,
        RichTokenVisual::Keycap {
            caption: "B".into(),
            fill: Color::BLACK,
            ink: Color::WHITE,
        }
    ));
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 96.0])).with_text(&mut text, 1.0));
    let rects: Vec<_> = text.inline_boxes(&tree, id).collect();
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0].1.y, rects[1].1.y);
    assert!(rects[0].1.x + rects[0].1.width < rects[1].1.x);
    assert!(
        rects[0].1.y >= 16.0,
        "mixed CJK/Latin wraps before the combo"
    );
    let mut draw = DrawList::new();
    let mut paint = PaintCache::new();
    let draw_sprite = |draw: &DrawList| {
        draw.commands()
            .iter()
            .find_map(|command| match *command {
                DrawCmd::Sprite {
                    texture,
                    bounds,
                    uv,
                    ..
                } => Some((texture, bounds, uv)),
                _ => None,
            })
            .unwrap()
    };
    extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
    assert!(
        draw.commands().iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::BLACK)
        )
    );
    assert!(draw.commands().iter().any(|command| {
        match *command {
            DrawCmd::Sprite {
                texture: TextureId(21),
                paint: Some(paint),
                ..
            } => draw
                .texture_paint(paint)
                .and_then(|paint| paint.radial_fill)
                .is_some_and(|fill| fill.amount == 0.5),
            _ => false,
        }
    }));
    let (before_texture, before_bounds, _) = draw_sprite(&draw);
    tree.clear_dirty();
    text.track_reshapes(8);
    assert!(tree.set_rich_token_visual(
        id,
        8,
        RichTokenVisual::Sprite {
            texture: TextureId(12),
            uv: UvRect {
                u0: 0.5,
                ..UvRect::FULL
            },
            tint: Color::WHITE,
            mirror: MirrorPolicy::None,
            hold: None,
        }
    ));
    extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut draw);
    let (texture, bounds, uv) = draw_sprite(&draw);
    assert_ne!(before_texture, texture);
    assert_eq!(bounds, before_bounds);
    assert_eq!(uv.u0, 0.5);
    assert_eq!(tree.dirty_flags(id), DirtyFlags::PAINT);
    assert_eq!(text.drain_reshapes().0.count(), 0);
    assert_eq!(
        tree.semantic_node(id).unwrap().label.as_deref(),
        Some(alt.as_str())
    );
}

#[test]
fn rtl_mirrors_only_directional_sprites() {
    let mut rich = RichText::default();
    for slot in [1, 2] {
        RichToken::new(slot, [16.0; 2], "arrow".into())
            .unwrap()
            .append(&mut rich, &mut String::new());
    }
    let mut tree = UiTree::new();
    let id = tree.spawn(NodeKind::RichText(Arc::new(rich)), NodeStyle::default());
    tree.node_mut(id)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.direction = TextDirection::Rtl;
        })))
        .unwrap();
    for (slot, policy) in [(1, MirrorPolicy::None), (2, MirrorPolicy::Directional)] {
        tree.set_rich_token_visual(
            id,
            slot,
            RichTokenVisual::Sprite {
                texture: TextureId(slot as u32),
                uv: UvRect::FULL,
                tint: Color::WHITE,
                mirror: policy,
                hold: None,
            },
        );
    }
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])).with_text(&mut text, 1.0));
    let mut draw = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut PaintCache::new(), 1.0, &mut draw);
    let uvs: std::collections::BTreeMap<_, _> = draw
        .commands()
        .iter()
        .filter_map(|command| match *command {
            DrawCmd::Sprite { texture, uv, .. } => Some((texture.0, [uv.u0, uv.u1])),
            _ => None,
        })
        .collect();
    assert_eq!(uvs[&1], [0.0, 1.0]);
    assert_eq!(uvs[&2], [1.0, 0.0]);
}

#[test]
fn a_nested_glossary_link_wins_and_returns_its_shaped_anchor() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(96.0);
        }),
    );
    let rich = RichText {
        text: "Alice".into(),
        spans: vec![
            TextSpan {
                range: 0..5,
                link_id: Some("character".into()),
                ..Default::default()
            },
            TextSpan {
                range: 2..4,
                link_id: Some("nickname".into()),
                underline: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let id = tree
        .spawn_child(
            root,
            NodeKind::RichText(Arc::new(rich)),
            NodeStyle::default().with(|style| {
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(AHEM);
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 96.0])).with_text(&mut text, 1.0));
    let outer = tree.hit_test_rich_span(id, [8.0, 8.0], &mut text).unwrap();
    assert_eq!(outer.span.link_id, "character");
    let inner = tree.hit_test_rich_span(id, [40.0, 8.0], &mut text).unwrap();
    assert_eq!(inner.span.link_id, "nickname");
    assert_eq!(inner.span.range, 2..4);
    assert_eq!((inner.bounds.x, inner.bounds.width), (32.0, 16.0));
    assert!(inner.bounds.contains(40.0, 8.0));
    assert!(
        tree.hit_test_rich_span(id, [40.0, 40.0], &mut text)
            .is_none()
    );

    assert!(tree.set_focus_in(root, id));
    let mut parent_layer = None;
    for hit in [outer, inner] {
        let anchor = hit.surface_bounds(&tree, id).unwrap();
        let target = PlacementTarget::Point([anchor.x, anchor.y + anchor.height]);
        let tip = tree.spawn(NodeKind::Text(hit.span.link_id), NodeStyle::default());
        tree.open_layer(
            root,
            Layer::new(tip, LayerKind::Tooltip).with(|layer| {
                layer.anchor = parent_layer.or(Some(id));
                layer.parent_layer = parent_layer;
                layer.placement = Some(Placement::default());
                layer.placement_target = Some(target);
            }),
        )
        .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 96.0])).with_text(&mut text, 1.0));
        assert_eq!(tree.layer_placement(tip).unwrap().target, target);
        assert_eq!(tree.focused(), Some(id));
        if let Some(parent) = parent_layer {
            assert_eq!(tree.layers().open_child_layers(parent), 1);
        }
        parent_layer = Some(tip);
    }
}

#[test]
fn variations_select_a_distinct_font_instance_per_span() {
    let mut tree = UiTree::new();
    let id: NodeId = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: "AA".into(),
            spans: vec![TextSpan {
                range: 1..2,
                font_variations: Some([(*b"wght", 750.0)].into_iter().collect()),
                font_features: Some([(*b"kern", 0)].into_iter().collect()),
                ..Default::default()
            }],
            ..Default::default()
        })),
        NodeStyle::default(),
    );
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(AMSTELVAR_AVAR2_A);
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 96.0])).with_text(&mut text, 1.0));
    let mut draw = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut PaintCache::new(), 1.0, &mut draw);
    let [first, second] = draw.glyphs() else {
        panic!("expected two shaped glyphs")
    };
    let normal = text.font(first.key.font_id).unwrap();
    let varied = text.font(second.key.font_id).unwrap();
    assert_ne!(normal.normalized_coords, varied.normalized_coords);
}
