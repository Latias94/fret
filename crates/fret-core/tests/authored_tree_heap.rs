use allocation_counter::measure;
use fret_core::layout::{
    EdgeInsets, FlexDirection, GridTrack, LayoutPass, Length, Overflow, ScrollMode, ViewportMetrics,
};
use fret_core::{NodeId, NodeKind, NodeStyle, UiTree, UiValue};
use fret_render::{BoxShadow, Color, Corners, QuadDecoration};

const NODE_COUNT: usize = 10_000;

fn authored_tree() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Column),
    );
    let cell = NodeStyle::default().with(|style| {
        style.width = Length::Px(24.0);
        style.height = Length::Px(16.0);
        style.padding = EdgeInsets::all(Length::Px(2.0));
        style.background = Color::WHITE;
    });
    // One root, 99 rows, and 100 authored cells per row.
    for _ in 0..99 {
        let row = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        for _ in 0..100 {
            tree.spawn_child(row, NodeKind::Box, cell.clone()).unwrap();
        }
    }
    tree.clear_dirty();
    (tree, root)
}

#[test]
fn authored_tree_retains_measurable_heap_before_and_after_layout() {
    let mut fixture = None;
    let authored = measure(|| fixture = Some(authored_tree()));
    let (mut tree, root) = fixture.unwrap();
    assert_eq!(tree.len(), NODE_COUNT);
    let node_kind_bytes = std::mem::size_of::<NodeKind>();
    assert!(node_kind_bytes <= 48, "NodeKind is {node_kind_bytes} bytes");

    let first_layout = measure(|| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([2_400.0, 1_600.0])));
        tree.clear_dirty();
    });
    assert!(tree.bounds(root).is_some_and(|bounds| bounds.height > 0.0));

    // Each phase reports signed net bytes while the tree is still alive.
    // Measure destruction separately to check that all retained allocations balance.
    let laid_out_bytes = authored.bytes_current + first_layout.bytes_current;
    let teardown = measure(|| drop(tree));
    assert!(authored.bytes_current > 0);
    assert!(laid_out_bytes > 0);
    if cfg!(target_pointer_width = "64") {
        assert!(
            authored.bytes_current <= 8_350_000,
            "authored tree retains {} bytes",
            authored.bytes_current
        );
        assert!(
            laid_out_bytes <= 8_600_000,
            "laid out tree retains {laid_out_bytes} bytes"
        );
    }
    assert_eq!(laid_out_bytes + teardown.bytes_current, 0);
    assert_eq!(
        authored.count_current + first_layout.count_current + teardown.count_current,
        0
    );
    println!(
        "{NODE_COUNT} nodes: authored_live_bytes={}, laid_out_live_bytes={laid_out_bytes}, node_kind_bytes={node_kind_bytes}",
        authored.bytes_current
    );
}

#[test]
fn hot_style_setters_do_not_clone_authored_grid_tracks_or_decoration() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.grid_template_columns = vec![GridTrack::fr(1.0); 64];
            style.decoration = Some(QuadDecoration {
                shadows: (0..3)
                    .map(|_| BoxShadow {
                        color: Color::WHITE,
                        inset: true,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
        }),
    );
    assert!(tree.node_mut(root).is_ok_and(|mut node| {
        node.apply_property("margin-left", &UiValue::Length(Length::Px(0.0)))
    }));
    assert!(
        tree.node_mut(root)
            .is_ok_and(|mut node| node.apply_property("margin-left", &UiValue::Null))
    );

    let setter_allocations = measure(|| {
        tree.node_mut(root)
            .and_then(|mut node| node.set_opacity(0.5))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| node.set_corners(Corners::all(2.0)))
            .unwrap();
        tree.node_mut(root)
            .and_then(|mut node| node.set_border(1.0, Color::BLACK))
            .unwrap();
        assert!(tree.node_mut(root).is_ok_and(|mut node| {
            node.apply_property("background", &UiValue::Color(Color::WHITE))
        }));
        assert!(tree.node_mut(root).is_ok_and(|mut node| {
            node.apply_property("margin-left", &UiValue::Length(Length::Px(0.0)))
        }));
        assert!(
            tree.node_mut(root)
                .is_ok_and(|mut node| node.apply_property("margin-left", &UiValue::Null))
        );
    });
    let style = tree.style(root).unwrap();
    assert_eq!(style.grid_template_columns.len(), 64);
    let decoration = style.decoration.unwrap();
    assert_eq!(decoration.shadows.len(), 3);
    assert_eq!(decoration.shadows[0].color, Color::WHITE);
    assert_eq!(style.opacity, 0.5);
    assert_eq!(style.corners, Corners::all(2.0));
    assert_eq!(style.border_width, 1.0);
    assert_eq!(style.background, Color::WHITE);
    assert_eq!(style.margin, EdgeInsets::ZERO);
    assert_eq!(setter_allocations.count_total, 0);
}

#[test]
fn scroll_and_clip_queries_allocate_nothing_for_heap_backed_styles() {
    let mut tree = UiTree::new();
    let style = NodeStyle::default().with(|style| {
        style.grid_template_columns = vec![GridTrack::fr(1.0); 64];
    });
    let visible = tree.spawn(NodeKind::Box, style.clone());
    let overflow = style
        .clone()
        .with(|style| style.overflow_x = Overflow::Scroll);
    let scrolling = tree.spawn(NodeKind::Box, overflow.clone());
    let clipped = tree.spawn(
        NodeKind::Box,
        overflow.with(|style| style.scroll_mode = ScrollMode::Never),
    );
    let reveal = tree.spawn(
        NodeKind::Box,
        style.with(|style| style.reveal_height = Some(0.5)),
    );
    let removed = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(tree.remove_subtree(removed));

    let allocations = measure(|| {
        for (id, scrolls, clips) in [
            (visible, false, false),
            (scrolling, true, true),
            (clipped, false, true),
            (reveal, false, true),
            (removed, false, false),
        ] {
            assert_eq!(tree.node_scrolls(id), scrolls);
            assert_eq!(tree.node_clips_children(id), clips);
        }
    });
    assert_eq!(allocations.count_total, 0);
}
