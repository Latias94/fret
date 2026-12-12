use std::time::Instant;

use allocation_counter::measure;
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    paint::{PaintCache, extract_draw_list_unobserved},
    text::{TextLayoutCache, TextStyle},
};
use fret_render::{Color, DrawList};

const ROWS: usize = 3_000;
const STEPS: usize = 24;
const SAMPLES: usize = 2 * STEPS;

fn eager_list() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
            style.height = Length::Vh(100.0);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    tree.spawn_child(
        root,
        NodeKind::Box,
        NodeStyle::default().with(|style| style.height = Length::Px(32.0)),
    )
    .unwrap();
    let scroll = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_direction = FlexDirection::Column;
                style.flex_grow = 1.0;
                style.flex_basis = Length::Px(0.0);
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    let row = NodeStyle::default().with(|style| {
        style.height = Length::Px(24.0);
        style.flex_shrink = 0.0;
        style.text_color = Color::WHITE;
    });
    for index in 0..ROWS {
        let id = tree
            .spawn_child(
                scroll,
                NodeKind::Text(format!("Message {index}").into()),
                row.clone(),
            )
            .unwrap();
        tree.node_mut(id)
            .unwrap()
            .set_text_style(Some(
                TextStyle::default().with(|style| style.font_size = Length::Px(12.0)),
            ))
            .unwrap();
    }
    (tree, root)
}

fn run_layout(tree: &mut UiTree, text: &mut TextLayoutCache, size: [f32; 2]) {
    tree.layout(LayoutPass::new(ViewportMetrics::new(size)).with_text(text, 1.0));
    tree.clear_dirty();
}

fn text_cache(bytes: usize) -> TextLayoutCache {
    let mut text = TextLayoutCache::with_budget(bytes);
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    text
}

#[test]
fn eager_list_resize_matches_fresh_layout_at_all_sizes_without_reshaping() {
    let (mut tree, root) = eager_list();
    let mut text = text_cache(8 * 1024 * 1024);
    let (mut paint, mut list) = (PaintCache::new(), DrawList::new());
    let viewport = |step: usize| {
        let stride = step.min(SAMPLES - step) as u32;
        [
            (640 + 560 * stride / 24) as f32,
            (480 + 320 * stride / 24) as f32,
        ]
    };
    let mut frame = |tree: &mut UiTree, text: &mut TextLayoutCache, step| {
        run_layout(tree, text, viewport(step));
        extract_draw_list_unobserved(tree, root, text, &mut paint, 1.0, &mut list);
        assert!(!list.glyphs().is_empty());
    };
    for step in 0..SAMPLES {
        frame(&mut tree, &mut text, step);
    }

    text.track_reshapes(ROWS * 4);
    let mut measures = [(0, 0, 0); SAMPLES];
    let mut shapes = 0;
    for (step, sample) in measures.iter_mut().enumerate() {
        let start = Instant::now();
        let allocations = measure(|| frame(&mut tree, &mut text, step));
        *sample = (
            start.elapsed().as_micros(),
            allocations.bytes_total,
            allocations.count_total,
        );
        let (reshapes, overflowed) = text.drain_reshapes();
        assert!(!overflowed);
        shapes += reshapes.count();
    }
    measures.sort_unstable();
    let (median_us, _, _) = measures[SAMPLES / 2];
    let max_bytes = measures.iter().map(|sample| sample.1).max().unwrap();
    let max_allocations = measures.iter().map(|sample| sample.2).max().unwrap();
    println!(
        "{ROWS} eager rows, {SAMPLES} warmed resize frames (layout + draw extraction): {median_us} us median, {max_bytes} B / {max_allocations} allocations max, {shapes} Parley shapes"
    );
    assert_eq!(shapes, 0);
    // Flexbox still reserves its item and line arrays when the viewport changes.
    assert!(max_allocations <= 6, "{max_allocations} heap allocations");
    assert!(max_bytes <= 800_000, "{max_bytes} B of heap traffic");

    frame(&mut tree, &mut text, 0);
    let still = measure(|| frame(&mut tree, &mut text, 0));
    assert_eq!((still.bytes_total, still.count_total), (0, 0));

    for step in [0, STEPS / 4, STEPS / 2, STEPS, SAMPLES - STEPS / 2] {
        frame(&mut tree, &mut text, step);
        let (mut fresh, _) = eager_list();
        run_layout(
            &mut fresh,
            &mut text_cache(128 * 1024 * 1024),
            viewport(step),
        );
        for (cached, reference) in tree.node_ids().zip(fresh.node_ids()) {
            assert_eq!(
                tree.bounds(cached),
                fresh.bounds(reference),
                "step {step}, node {cached:?}"
            );
            assert_eq!(
                tree.layout_metrics(cached),
                fresh.layout_metrics(reference),
                "step {step}, node {cached:?}"
            );
        }
    }
}
