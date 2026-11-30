use fret_core::{
    NodeKind, NodeStyle, UiTree, UiValue,
    layout::{EdgeInsets, Length, Position, ViewportMetrics, layout_tree_with_text},
    paint::extract_draw_list,
    text::{TextLayoutCache, TextStyle},
};
use fret_render::{Color, DrawCmd, DrawList, GlyphRunSource, Icon, IconPath, IconStyle, UiSurface};
use fret_wgpu::{UiPassState, WgpuUiRenderer, ortho_projection};

use super::{SIDE, TARGET, assert_no_upload, at, headless_gpu, render_pixels};

#[test]
fn vector_icon_shares_text_batch_and_rasterizes_stroke_and_fill_at_each_dpi() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let style = |x, y, width, height, color| {
        NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.inset = EdgeInsets {
                left: Some(Length::Px(x)),
                top: Length::Px(y),
                ..Default::default()
            };
            style.width = Length::Px(width);
            style.height = Length::Px(height);
            style.text_color = color;
        })
    };
    let icon = Icon::new([
        IconPath::new("M3 5.5h18", IconStyle::Stroke { width: 1.0 }),
        IconPath::new(
            "M12 10a6 6 0 1 1 0 12a6 6 0 1 1 0-12z M12 13a3 3 0 1 1 0 6a3 3 0 1 1 0-6z",
            IconStyle::EvenOddFill,
        ),
        IconPath::new("M19 1h3v3h-3z", IconStyle::Fill),
    ]);
    let icon_node = tree
        .spawn_child(
            root,
            NodeKind::Icon(icon),
            style(4.0, 4.0, 32.0, 24.0, super::BLUE),
        )
        .unwrap();
    let label = tree
        .spawn_child(
            root,
            NodeKind::Text("A".into()),
            style(40.0, 4.0, 22.0, 24.0, super::RED),
        )
        .unwrap();
    tree.set_text_style(
        label,
        Some(TextStyle::default().with(|style| {
            style.font_family = "Ahem".into();
            style.font_size = Length::Px(16.0);
        })),
    )
    .unwrap();

    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let mut list = DrawList::new();
    let surface = |scale: u32| {
        let side = SIDE as f32 / scale as f32;
        UiSurface::Offscreen {
            width: side,
            height: side,
            scale_factor: scale as f32,
        }
    };
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState, scale| {
        let (width, height) = surface(scale).logical_size();
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [ortho_projection(width, height)],
            (TARGET, None),
        )
    };
    for scale in [1, 2] {
        let surface = surface(scale);
        layout_tree_with_text(
            &mut tree,
            ViewportMetrics::new(surface.logical_size()),
            &mut text,
            surface.scale_factor(),
        );
        extract_draw_list(&tree, root, &mut text, surface.scale_factor(), &mut list);
        assert!(matches!(
            list.commands(),
            [
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { index: 0, .. },
                    ..
                },
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Text { start: 0, count: 1 },
                    ..
                },
            ]
        ));
        assert_eq!(list.icons().len(), 1);
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, &list, TARGET, surface, &text)
            .unwrap();
        assert_eq!((stats.glyph_instances, stats.draw_calls), (2, 1));
        assert_eq!(renderer.glyph_atlas_page_count(), 1);
        assert!(stats.atlas_upload_bytes > 0);

        let pixels = capture(&renderer, &state, scale);
        let x = 20 * scale;
        // A one-pixel stroke at 1× covers exactly two full rows at 2×.
        // Upsampling the 1× mask would soften the edges of both of those rows.
        for y in 9 * scale..10 * scale {
            assert_eq!(
                at(&pixels, x, y),
                [0, 0, 255, 255],
                "{scale}× stroke row {y}"
            );
        }
        assert_eq!(at(&pixels, x, 9 * scale - 1), [0; 4]);
        assert_eq!(at(&pixels, x, 10 * scale), [0; 4]);
        assert_eq!(at(&pixels, 28 * scale, 6 * scale), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, 15 * scale, 20 * scale), [0, 0, 255, 255]);
        assert_eq!(at(&pixels, x, 20 * scale), [0; 4]);
        assert!((5 * scale..24 * scale).any(|y| at(&pixels, 44 * scale, y) == [255, 0, 0, 255]));
        assert_no_upload(
            renderer
                .prepare(&mut state, &queue, &list, TARGET, surface)
                .unwrap(),
        );
    }

    // Re-extracting a tint change retains the immutable icon and hence the mask.
    let tint = Color::from_linear(0.0, 1.0, 0.0, 0.5);
    assert!(tree.apply_property(icon_node, "color", &UiValue::Color(tint)));
    let hidpi = surface(2);
    extract_draw_list(&tree, root, &mut text, hidpi.scale_factor(), &mut list);
    let tinted = renderer
        .prepare(&mut state, &queue, &list, TARGET, hidpi)
        .unwrap();
    assert_eq!((tinted.atlas_upload_bytes, tinted.draw_calls), (0, 1));
    let pixels = capture(&renderer, &state, 2);
    let [r, g, b, a] = at(&pixels, 40, 18);
    assert_eq!([r, g, b], [0, a, 0]);
    assert!(a.abs_diff(128) <= 1);

    drop(state);
    assert_eq!(renderer.reclaim_unused_glyph_pages(), 1);
    let mut reopened = renderer.create_pass_state();
    let rebuilt = renderer
        .prepare_with_resolver(&mut reopened, &queue, &list, TARGET, hidpi, &text)
        .unwrap();
    assert_eq!((rebuilt.glyph_instances, rebuilt.draw_calls), (2, 1));
    assert!(rebuilt.atlas_upload_bytes > 0);
    assert!(
        capture(&renderer, &reopened, 2) == pixels,
        "reopened icon pixels changed"
    );
}
