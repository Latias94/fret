use fret_core::{
    layout::Direction,
    text::{ResolvedTextStyle, TextLayoutCache, TextStyle},
};
use fret_dockspace::{
    FretSurfaceMeasurer, TabTextNodes,
    dockspace::{
        geometry::LogicalRect,
        host::SurfaceMetrics,
        model::{ItemId, TabKey, TabLabel},
    },
};

#[test]
fn title_style_font_revision_and_scale_reshape_the_same_node() {
    let mut text = TextLayoutCache::new();
    assert!(
        text.register_font_bytes(include_bytes!(
            "../../fret-test/tests/fixtures/FiraMono-subset.ttf"
        )) > 0
    );
    text.track_reshapes(8);
    let mut nodes = TabTextNodes::new();
    let item = ItemId::new(1);
    let label = TabLabel::Item(item);
    let key = TabKey::for_item(item);
    let metrics = SurfaceMetrics::new(LogicalRect::new(0.0, 0.0, 400.0, 300.0).unwrap());
    let authored = TextStyle::default().with(|style| style.font_family = "Fira Mono".into());
    let style = authored.resolve(Direction::Ltr, None, 16.0);
    nodes.set_title(item, "Tab");
    let (width, first_glyph) = {
        let mut measurer = FretSurfaceMeasurer::new(&mut text, &mut nodes, style, 1.0, metrics);
        let width = measurer.tab_width(key, label);
        assert!(width > 0.0);
        assert_eq!(measurer.tab_width(key, label), width);
        (width, measurer.glyphs(key, label)[0].key)
    };
    let reshape_keys = text.drain_reshapes().0.collect::<Vec<_>>();
    assert_eq!(reshape_keys.len(), 1);
    let node_key = reshape_keys[0];

    nodes.set_title(item, "A longer tab title");
    let wider =
        FretSurfaceMeasurer::new(&mut text, &mut nodes, style, 1.0, metrics).tab_width(key, label);
    assert!(wider > width);
    assert_eq!(text.drain_reshapes().0.collect::<Vec<_>>(), [node_key]);

    let large = ResolvedTextStyle {
        font_size: 24.0,
        ..style
    };
    assert!(
        FretSurfaceMeasurer::new(&mut text, &mut nodes, large, 1.0, metrics).tab_width(key, label)
            > wider
    );
    assert_eq!(text.drain_reshapes().0.collect::<Vec<_>>(), [node_key]);

    let _ = text.font_collection_mut();
    FretSurfaceMeasurer::new(&mut text, &mut nodes, large, 1.0, metrics).tab_width(key, label);
    assert_eq!(text.drain_reshapes().0.collect::<Vec<_>>(), [node_key]);

    let scaled = FretSurfaceMeasurer::new(&mut text, &mut nodes, large, 2.0, metrics)
        .glyphs(key, label)[0]
        .key;
    assert!(scaled.size_px_q4 > first_glyph.size_px_q4);
    assert_eq!(text.drain_reshapes().0.collect::<Vec<_>>(), [node_key]);

    nodes.remove(&mut text, key);
    nodes.set_title(item, "Tab");
    FretSurfaceMeasurer::new(&mut text, &mut nodes, style, 1.0, metrics).tab_width(key, label);
    let new_keys = text.drain_reshapes().0.collect::<Vec<_>>();
    assert_eq!(new_keys.len(), 1);
    assert_eq!(new_keys[0].0, node_key.0);
    assert_ne!(new_keys[0].1, node_key.1);
}
