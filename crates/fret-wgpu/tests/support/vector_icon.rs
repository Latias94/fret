use fret_core::{
    NodeKind, NodeStyle, UiTree, UiValue,
    layout::{EdgeInsets, LayoutPass, Length, Position, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{TextLayoutCache, TextStyle},
};
use fret_render::{Color, DrawCmd, DrawList, GlyphRunSource, Icon, IconPath, IconStyle, UiSurface};
use fret_wgpu::{GammaParams, UiPassState, WgpuUiRenderer, ortho_projection};

use super::{SIDE, SURFACE, TARGET, assert_no_upload, at, headless_gpu, projection, render_pixels};

fn absolute_style(x: f32, y: f32, width: f32, height: f32, color: Color) -> NodeStyle {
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
}

#[test]
fn icon_edges_keep_geometric_coverage_on_srgb_with_text_tuning() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let icon = Icon::new([IconPath::new("M3 5H21", IconStyle::Stroke { width: 1.0 })]);
    let cases = [
        (8, Color::WHITE),
        (40, Color::BLACK),
        (72, Color::from_srgb8(161, 161, 170, 255)),
    ];
    for (x, color) in cases {
        tree.spawn_child(
            root,
            NodeKind::Icon(icon.clone()),
            absolute_style(x as f32, 8.0, 24.0, 24.0, color),
        )
        .unwrap();
    }
    let mut text = TextLayoutCache::new();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new(SURFACE.logical_size().into()))
            .with_text(&mut text, SURFACE.scale_factor()),
    );
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        SURFACE.scale_factor(),
        &mut list,
    );

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState, target| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (target, None),
        )
    };
    let stats = renderer
        .prepare(&mut state, &queue, &list, TARGET, SURFACE)
        .unwrap();
    assert_eq!(stats.glyph_instances as usize, cases.len());
    assert_eq!(stats.draw_calls, 1);
    let reference = capture(&renderer, &state, TARGET);

    let srgb = TARGET.with_color_format(wgpu::TextureFormat::Bgra8UnormSrgb);
    renderer
        .prepare(&mut state, &queue, &list, srgb, SURFACE)
        .unwrap();
    let baseline = capture(&renderer, &state, srgb);
    assert!(
        baseline
            .iter()
            .zip(&reference)
            .all(|(srgb, linear)| srgb[3] == linear[3])
    );
    for (left, tint) in cases {
        let x = left + 12;
        let [b, g, r, a] = at(&baseline, x, 12);
        assert!((120..136).contains(&a), "{tint:?} edge alpha {a}");
        let premultiplied = Color::from_srgb8(r, g, b, a);
        let coverage = f32::from(at(&reference, x, 12)[3]) / 255.0;
        assert!(
            [premultiplied.r, premultiplied.g, premultiplied.b]
                .into_iter()
                .zip([tint.r, tint.g, tint.b])
                .all(|(channel, original)| (channel - original * coverage).abs() <= 0.008),
            "{tint:?} edge with coverage {coverage} decoded to {premultiplied:?}"
        );
    }

    renderer.set_gamma(GammaParams {
        gamma: 1.8,
        contrast: 0.5,
    });
    assert_eq!(capture(&renderer, &state, srgb), baseline);
}

#[test]
fn vector_icon_shares_text_batch_and_rasterizes_stroke_and_fill_at_each_dpi() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let icon = Icon::new([
        IconPath::new("M3e0 5.5a0 5 0 0 1 18 0", IconStyle::Stroke { width: 1.0 }),
        IconPath::new(
            "M12 10a6 6 0 1 1 0 12a6 6 0 1 1 0-12z M12 13a3 3 0 1 1 0 6a3 3 0 1 1 0-6z",
            IconStyle::EvenOddFill,
        ),
        IconPath::new("M19 1h3v3h-3z", IconStyle::Fill),
        IconPath::new("M0 0H24V24H0Z L", IconStyle::Fill),
    ]);
    let icon_node = tree
        .spawn_child(
            root,
            NodeKind::Icon(icon),
            absolute_style(4.0, 4.0, 32.0, 24.0, super::BLUE),
        )
        .unwrap();
    let label = tree
        .spawn_child(
            root,
            NodeKind::Text("A".into()),
            absolute_style(40.0, 4.0, 22.0, 24.0, super::RED),
        )
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| {
                style.font_family = "Ahem".into();
                style.font_size = Length::Px(16.0);
            })))
        })
        .unwrap();

    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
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
        tree.layout(
            LayoutPass::new(ViewportMetrics::new(surface.logical_size().into()))
                .with_text(&mut text, surface.scale_factor()),
        );
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut PaintCache::new(),
            surface.scale_factor(),
            &mut list,
        );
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
    assert!(
        tree.node_mut(icon_node)
            .is_ok_and(|mut node| node.apply_property("color", &UiValue::Color(tint)))
    );
    let hidpi = surface(2);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        hidpi.scale_factor(),
        &mut list,
    );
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
