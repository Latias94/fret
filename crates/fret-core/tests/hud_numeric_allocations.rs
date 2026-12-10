use std::io::Write as _;

use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{EdgeInsets, LayoutPass, Length, Position, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{TextLayoutCache, TextStyle, WhiteSpace},
};
use fret_render::{Color, DrawList};

#[test]
fn warmed_hud_telemetry_updates_and_extracts_without_allocating() {
    const COUNTERS: usize = 16;
    const DAMAGE_SLOTS: usize = 128;
    const WARMUP: usize = 16;
    const SAMPLES: usize = 200;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let nodes: [_; COUNTERS + DAMAGE_SLOTS] = std::array::from_fn(|index| {
        let node = tree
            .spawn_child(
                root,
                NodeKind::Text("0".into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(56.0);
                    style.height = Length::Px(22.0);
                    style.clip_children = true;
                    style.position = Position::Absolute;
                    style.inset = EdgeInsets {
                        left: Some(Length::Px((index % COUNTERS) as f32 * 60.0)),
                        top: Length::Px((index / COUNTERS) as f32 * 24.0),
                        ..Default::default()
                    };
                    style.text_color = Color::WHITE;
                }),
            )
            .unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_text_style(Some(TextStyle::default().with(|style| {
                style.font_size = Length::Px(12.0);
                style.white_space = WhiteSpace::NoWrap;
            })))
            .unwrap();
        node
    });
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    let mut prior_fingerprint = draw.fingerprint();
    let viewport = ViewportMetrics::new([960.0, 768.0]);
    let mut frame = |text: &mut TextLayoutCache, sample: usize| {
        let mut glyph_count = 0;
        for (index, &node) in nodes.iter().enumerate() {
            let event = sample + index * 611;
            let amount = 100 + event % 9_900;
            let mut bytes = [0; 23];
            let mut remaining = bytes.as_mut_slice();
            match index {
                0..=3 => write!(remaining, "-{amount}"),
                4..=7 => write!(remaining, "+{amount}%"),
                8..=11 => write!(remaining, "{},{:03}", amount / 1_000, amount % 1_000),
                12..=13 => write!(remaining, "x{amount}"),
                14..=15 => write!(remaining, "{amount} fps"),
                _ if event.is_multiple_of(5) => write!(remaining, "{amount}!"),
                _ => write!(remaining, "{amount}"),
            }
            .unwrap();
            let len = 23 - remaining.len();
            let value = std::str::from_utf8(&bytes[..len]).unwrap();
            tree.set_text_decorative_fixed(node, value).unwrap();
            glyph_count += len;
        }
        tree.layout(LayoutPass::new(viewport).with_text(text, 1.0));
        extract_draw_list(&tree, root, text, &mut paint, 1.0, &mut draw);
        tree.clear_dirty();
        assert_eq!(draw.glyphs().len(), glyph_count);
        let fingerprint = draw.fingerprint();
        assert_ne!(fingerprint, prior_fingerprint);
        prior_fingerprint = fingerprint;
    };
    for sample in 0..WARMUP {
        frame(&mut text, sample);
    }
    text.track_reshapes(8);
    let mut allocated = [0; SAMPLES];
    for (sample, bytes) in allocated.iter_mut().enumerate() {
        *bytes = allocation_counter::measure(|| frame(&mut text, WARMUP + sample)).bytes_total;
    }
    assert_eq!(text.drain_reshapes().0.count(), 0);
    allocated.sort_unstable();
    let max = allocated[SAMPLES - 1];
    println!(
        "HUD text: {} B/frame median, {max} B/frame max, {} B over {SAMPLES} frames",
        allocated[SAMPLES / 2],
        allocated.iter().sum::<u64>(),
    );
    assert_eq!(max, 0);
}
