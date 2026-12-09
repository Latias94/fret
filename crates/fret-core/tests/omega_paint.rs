use allocation_counter::measure;
use fret_core::{
    DirtyFlags, NodeKind, NodeStyle, ThemedBackground, UiTree,
    layout::{LayoutPass, Length, ViewportMetrics},
    omega::{
        InkSlotId, MetricField, OmegaNodeFlags, TextLeafPayload, TextMetrics, TextOutline,
        ThemeContextId, ThemeMetricValue, ThemeScopeDiff, TokenSchemaId, TokenSlotId,
    },
    paint::{PaintCache, extract_draw_list},
    text::{TextLayoutCache, TextStyle},
};
use fret_render::{
    BgImageRomTemplate, Color, DrawCmd, DrawList, GradientRomTemplate, PaintInkRef, PaintTemplateId,
};

const GRADIENT: PaintTemplateId = PaintTemplateId(0);
const INK: PaintInkRef = PaintInkRef(0);

fn register_gradient(tree: &mut UiTree) {
    tree.set_gradient_template(
        GRADIENT,
        GradientRomTemplate {
            kind: 0,
            stop_count: 2,
            flags: 0,
            angle_or_from_rad: 0.0,
            center: [0.5; 2],
            stops_ink: [INK; 8],
            stops_pos: [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        },
    );
}

#[test]
fn extraction_resolves_lexical_paint_and_keeps_exiting_paint_frozen() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = NodeStyle::default().with(|style| {
        style.width = Length::Px(30.0);
        style.height = Length::Px(20.0);
    });
    let host = tree
        .spawn_child(root, NodeKind::Box, panel.clone())
        .unwrap();
    let light = tree
        .spawn_child(
            host,
            NodeKind::Box,
            panel.clone().with(|style| {
                style.border_width = 2.0;
                style.border_color = Color::WHITE;
            }),
        )
        .unwrap();
    let dark = tree.spawn_child(root, NodeKind::Box, panel).unwrap();
    let [day, night, accent] = [ThemeContextId(1), ThemeContextId(2), ThemeContextId(3)];
    let [red, blue, green] = [
        Color::from_linear(1.0, 0.0, 0.0, 1.0),
        Color::from_linear(0.0, 0.0, 1.0, 1.0),
        Color::from_linear(0.0, 1.0, 0.0, 1.0),
    ];
    for (context, color) in [(day, red), (night, blue), (accent, green)] {
        tree.set_themed_paint_ink(Some(context), INK, color);
    }
    let day_scope = tree.mount_theme_scope(host, day, [0; 4]).unwrap();
    tree.mount_theme_scope(dark, night, [0; 4]).unwrap();
    assert_eq!(tree.node_theme_context(light), Some(day));
    register_gradient(&mut tree);
    let image = PaintTemplateId(1);
    tree.set_bg_image_template(
        image,
        BgImageRomTemplate {
            asset_id: 1,
            tint: INK,
            fit: 0,
            repeat: 0,
            sampling: 0,
            flags: 0,
            slice_insets: [0.0; 4],
        },
    );
    for (node, image) in [(light, Some(image)), (dark, None)] {
        assert!(tree.set_node_themed_background(
            node,
            ThemedBackground {
                gradient: Some(GRADIENT),
                image,
            }
        ));
    }

    let view = ViewportMetrics::new([100.0, 60.0]);
    tree.layout(LayoutPass::new(view));
    let light_bounds = tree.bounds(light).unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut extract = |tree: &UiTree| {
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        let rows = list.paint_payloads().unwrap();
        let mut colors = list.commands().iter().filter_map(|command| match *command {
            DrawCmd::SdfQuad {
                paint: Some(id), ..
            } => list
                .quad_gradient(id)
                .map(|idx| rows.gradient(idx).unwrap().stop_colors[0]),
            _ => None,
        });
        let result = [colors.next().unwrap(), colors.next().unwrap()];
        assert!(colors.next().is_none());
        let backgrounds: Vec<_> = list.commands().iter().filter(|command| matches!(command,
            DrawCmd::SdfQuad { bounds, .. } | DrawCmd::Sprite { bounds, .. } if *bounds == light_bounds
        )).collect();
        let [
            DrawCmd::SdfQuad {
                paint: Some(fill), ..
            },
            DrawCmd::Sprite {
                paint: Some(image), ..
            },
            DrawCmd::SdfQuad {
                paint: Some(border),
                ..
            },
        ] = backgrounds.as_slice()
        else {
            panic!("expected fill, image and border in order");
        };
        assert!(list.quad_gradient(*fill).is_some());
        assert!(list.quad_gradient(*border).is_none());
        let image = list.texture_bg_image(*image).unwrap();
        assert_eq!(rows.bg_image(image.index).unwrap().tint_rgba, result[0]);
        result
    };

    assert_eq!(extract(&tree), [red.to_array(), blue.to_array()]);
    tree.clear_dirty();
    assert!(tree.switch_theme_scope(day_scope, accent, ThemeScopeDiff::PAINT));
    assert!(tree.has_dirty_visuals());
    assert!(
        tree.dirty_nodes()
            .iter()
            .all(|&node| !tree.dirty_flags(node).contains(DirtyFlags::LAYOUT))
    );
    assert_eq!(tree.bounds(light), Some(light_bounds));
    assert_eq!(extract(&tree), [green.to_array(), blue.to_array()]);

    assert!(tree.reserve_exit_snapshots(1));
    let exit = tree.begin_exit_snapshot(light, 1).unwrap();
    assert!(tree.switch_theme_scope(day_scope, day, ThemeScopeDiff::PAINT));
    tree.layout(LayoutPass::new(view));
    assert_eq!(extract(&tree), [green.to_array(), blue.to_array()]);
    assert!(tree.set_exit_snapshot_remaining_tracks(exit, 0));
    tree.begin_omega_frame();
    assert!(tree.kind(light).is_none());
}

#[test]
fn partial_themes_share_local_inks_and_resolve_each_ancestor_ink() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [day, night, accent] = [1, 2, 3].map(ThemeContextId);
    let [local, inherited] = [2, 3].map(TokenSchemaId);
    let [local_ink, inherited_ink] = [local, inherited]
        .map(|schema| PaintInkRef(InkSlotId::from_token(schema, TokenSlotId(0)).0));
    let [red, green, blue] = [
        Color::from_linear(1.0, 0.0, 0.0, 1.0),
        Color::from_linear(0.0, 1.0, 0.0, 1.0),
        Color::from_linear(0.0, 0.0, 1.0, 1.0),
    ];
    tree.set_themed_paint_ink(Some(accent), local_ink, red);
    tree.set_themed_paint_ink(Some(day), inherited_ink, green);
    tree.set_themed_paint_ink(Some(night), inherited_ink, blue);
    let image = PaintTemplateId(1);
    tree.set_gradient_template(
        GRADIENT,
        GradientRomTemplate {
            kind: 0,
            stop_count: 2,
            flags: 0,
            angle_or_from_rad: 0.0,
            center: [0.5; 2],
            stops_ink: [local_ink, inherited_ink, INK, INK, INK, INK, INK, INK],
            stops_pos: [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        },
    );
    tree.set_bg_image_template(
        image,
        BgImageRomTemplate {
            asset_id: 1,
            tint: inherited_ink,
            fit: 0,
            repeat: 0,
            sampling: 0,
            flags: 0,
            slice_insets: [0.0; 4],
        },
    );
    let scopes = [day, night].map(|context| {
        let parent = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let scope = tree
            .mount_theme_scope(parent, context, [1 << inherited.0, 0, 0, 0])
            .unwrap();
        let child = tree
            .spawn_child(
                parent,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(24.0);
                    style.height = Length::Px(20.0);
                }),
            )
            .unwrap();
        tree.mount_theme_scope(child, accent, [1 << local.0, 0, 0, 0])
            .unwrap();
        assert!(tree.set_node_themed_background(
            child,
            ThemedBackground {
                gradient: Some(GRADIENT),
                image: Some(image),
            }
        ));
        scope
    });
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut check = |tree: &UiTree, expected: [Color; 2]| {
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        let rows = list.paint_payloads().unwrap();
        let stops = list.commands().iter().filter_map(|command| match *command {
            DrawCmd::SdfQuad {
                paint: Some(id), ..
            } => list
                .quad_gradient(id)
                .map(|index| rows.gradient(index).unwrap().stop_colors),
            _ => None,
        });
        let tints = list.commands().iter().filter_map(|command| match *command {
            DrawCmd::Sprite {
                paint: Some(id), ..
            } => list
                .texture_bg_image(id)
                .map(|image| rows.bg_image(image.index).unwrap().tint_rgba),
            _ => None,
        });
        let expected = expected.map(Color::to_array);
        assert_eq!(
            stops
                .map(|colors| [colors[0], colors[1]])
                .collect::<Vec<_>>(),
            expected.map(|color| [red.to_array(), color]),
        );
        assert_eq!(tints.collect::<Vec<_>>(), expected);
    };

    check(&tree, [green, blue]);
    assert!(tree.switch_theme_scope(scopes[0], night, ThemeScopeDiff::PAINT));
    check(&tree, [blue; 2]);
    tree.set_themed_paint_ink(Some(night), inherited_ink, Color::WHITE);
    check(&tree, [Color::WHITE; 2]);
    assert!(tree.switch_theme_scope(scopes[0], day, ThemeScopeDiff::PAINT));
    check(&tree, [green, Color::WHITE]);
}

#[test]
fn inherited_ink_and_font_size_are_projected_to_glyphs_and_frozen_during_exit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let nested = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let [text_node, sibling] = [nested, root].map(|parent| {
        tree.spawn_child(parent, NodeKind::Text("W".into()), NodeStyle::default())
            .unwrap()
    });
    let [light, dark, inner] = [1, 2, 3].map(ThemeContextId);
    let schema = TokenSchemaId(2);
    let mask = [1 << schema.0, 0, 0, 0];
    let foreground = InkSlotId::from_token(schema, TokenSlotId(0));
    let slot = TokenSlotId(1);
    let red = Color::from_linear(1.0, 0.0, 0.0, 1.0);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
    for (context, color) in [(light, red), (dark, blue), (inner, Color::BLACK)] {
        tree.set_themed_paint_ink(Some(context), PaintInkRef(foreground.0), color);
        assert!(tree.set_theme_metric_token(
            context,
            schema,
            slot,
            ThemeMetricValue::Length(Length::Vw(10.0)),
        ));
    }
    let outer = tree.mount_theme_scope(root, light, mask).unwrap();
    tree.mount_theme_scope(nested, inner, [0; 4]).unwrap();
    assert!(tree.set_node_typography(
        root,
        TextMetrics {
            font_size: MetricField::Token(schema, slot),
            ..TextMetrics::default()
        },
        foreground,
        OmegaNodeFlags::OVERRIDE_COLOR | OmegaNodeFlags::OVERRIDE_FONT_SIZE,
    ));
    assert!(tree.set_node_text_leaf_options(
        text_node,
        TextLeafPayload {
            text_outline: Some(TextOutline {
                width: 2.0,
                color: foreground
            }),
            ..TextLeafPayload::default()
        }
    ));

    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut frame = |tree: &mut UiTree, width, expected_runs: &[(Color, f32)], sizes: [u16; 2]| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([width, 80.0])).with_text(&mut text, 1.0));
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        let runs: Vec<_> = list
            .commands()
            .iter()
            .filter_map(|cmd| match *cmd {
                DrawCmd::GlyphRun {
                    color,
                    stroke_width,
                    ..
                } => Some((color, stroke_width)),
                _ => None,
            })
            .collect();
        assert_eq!(runs, expected_runs);
        assert_eq!(
            list.glyphs()
                .iter()
                .map(|glyph| glyph.key.size_px_q4)
                .collect::<Vec<_>>(),
            sizes
        );
        assert_eq!(
            tree.bounds(sibling).unwrap().width,
            f32::from(sizes[1]) / 16.0
        );
    };
    frame(
        &mut tree,
        100.0,
        &[(red, 2.0), (red, 0.0), (red, 0.0)],
        [160, 160],
    );
    tree.clear_dirty();
    assert!(tree.switch_theme_scope(outer, dark, ThemeScopeDiff::PAINT));
    assert!(tree.dirty_flags(text_node).is_empty());
    frame(
        &mut tree,
        200.0,
        &[(blue, 2.0), (blue, 0.0), (blue, 0.0)],
        [320, 320],
    );
    assert!(tree.reserve_exit_snapshots(1));
    tree.begin_exit_snapshot(text_node, 1).unwrap();
    assert!(tree.switch_theme_scope(outer, light, ThemeScopeDiff::PAINT));
    frame(
        &mut tree,
        300.0,
        &[(blue, 2.0), (blue, 0.0), (red, 0.0)],
        [320, 480],
    );
}

#[test]
fn every_warmed_numeric_hud_frame_formats_lays_out_and_extracts_without_allocating() {
    let mut tree = UiTree::new();
    let label = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(512.0);
            style.height = Length::Px(24.0);
        }),
    );
    tree.node_mut(label)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.tabular_nums = true;
            style.wrap = false;
        })))
        .unwrap();
    register_gradient(&mut tree);
    tree.set_themed_paint_ink(None, INK, Color::from_linear(0.2, 0.3, 0.4, 1.0));
    assert!(tree.set_node_themed_background(
        label,
        ThemedBackground {
            gradient: Some(GRADIENT),
            image: None,
        }
    ));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut frame = |value| {
        tree.begin_omega_frame();
        let handle = tree
            .format_into_scratch(format_args!("{value:026} ms"))
            .unwrap();
        assert!(tree.set_node_text_from_scratch(label, handle));
        tree.layout(LayoutPass::new(ViewportMetrics::new([512.0, 24.0])).with_text(&mut text, 1.0));
        extract_draw_list(&tree, label, &mut text, &mut paint, 1.0, &mut list);
        tree.clear_dirty();
        assert!(!list.glyphs().is_empty());
        (
            list.fingerprint(),
            list.paint_payloads().unwrap().cache_key(),
        )
    };
    let (first, payload) = frame(0);
    let (second, next_payload) = frame(1);
    assert_ne!(first, second);
    assert_eq!(payload, next_payload);
    // Warm the same solver, text and draw-cache slots used by the measured frames.
    for value in 2..12 {
        frame(value);
    }
    let total = measure(|| {
        for value in 12..252 {
            assert_eq!(frame(value).1, payload);
        }
    });
    assert_eq!(total.count_total, 0, "{total:?}");
    assert_eq!(total.count_current, 0, "{total:?}");
}
