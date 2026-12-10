//! Large-scale deterministic performance & scalability regression gates.
//!
//! Covers:
//! 1. 100,000-row virtual axis + pooled `UiTree` windowing & filter churn (`O(viewport)` nodes).
//! 2. 1,057-node nested Flexbox tree initial solve + incremental single-leaf relayout p99.
//! 3. 20 consecutive live hot-reload cycles with zero node leaks and bounded turnaround.

use std::time::{Duration, Instant};

use fret_base::{NodePool, PoolChange, ScrollAnchor, SizeModel, VirtualAxis};
use fret_core::{
    DirtyFlags, NodeKind, NodeStyle, UiTree,
    layout::{Display, FlexDirection, LayoutPass, Length, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::parse_blueprint;
use fret_test::FretTester;
use fret_tooling::standard_tags;

#[test]
fn virtual_axis_100k_rows_scroll_and_filter_stays_bounded() {
    const TOTAL_ROWS: usize = 100_000;
    const ROW_HEIGHT: f64 = 28.0;
    const VIEWPORT_HEIGHT: f64 = 560.0;

    let axis = VirtualAxis::new(TOTAL_ROWS, 1, SizeModel::Uniform(ROW_HEIGHT)).unwrap();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = NodePool::<usize>::default();

    // Verify 50 viewport hops across 100,000 rows keep mounted window O(viewport) and fast.
    let mut hop_durations_us = Vec::with_capacity(50);
    let max_offset = (TOTAL_ROWS as f64 * ROW_HEIGHT) - VIEWPORT_HEIGHT;
    for step in 0..50usize {
        let offset = max_offset * (step as f64 / 49.0);
        let started = Instant::now();
        let frame = axis.begin_frame(offset, VIEWPORT_HEIGHT, ScrollAnchor::Start);
        let plan = axis.plan(&frame, 2, &[], &[]);
        pool.reconcile(&mut tree, plan.indices(), |tree, change| {
            if let PoolChange::Bind { key, node, .. } = change {
                if tree.parent(node) != Some(root) {
                    tree.append_child(root, node).unwrap();
                }
                let _ = tree
                    .node_mut(node)
                    .and_then(|mut n| n.set_text(format!("Row #{key}")));
            }
        });
        let elapsed_us = started.elapsed().as_micros();
        hop_durations_us.push(elapsed_us);

        let mounted = plan.window.len();
        assert!(
            mounted > 0 && mounted <= 32,
            "100k virtual axis must stay O(viewport), mounted {mounted} rows at step {step}",
        );
        assert!(
            tree.len() <= 40,
            "100k virtualized UiTree must keep O(viewport) retained nodes, got {}",
            tree.len(),
        );
    }

    // Simulate filter narrowing (100k -> 1,500 -> 100k) and verify fast re-windowing.
    let filter_start = Instant::now();
    let filtered = VirtualAxis::new(1_500, 1, SizeModel::Uniform(ROW_HEIGHT)).unwrap();
    let f_frame = filtered.begin_frame(0.0, VIEWPORT_HEIGHT, ScrollAnchor::Start);
    let filtered_plan = filtered.plan(&f_frame, 2, &[], &[]);
    assert!(filtered_plan.window.len() <= 32);

    let restored = VirtualAxis::new(TOTAL_ROWS, 1, SizeModel::Uniform(ROW_HEIGHT)).unwrap();
    let r_frame = restored.begin_frame(max_offset * 0.5, VIEWPORT_HEIGHT, ScrollAnchor::Start);
    let restored_plan = restored.plan(&r_frame, 2, &[], &[]);
    assert!(restored_plan.window.len() <= 32);
    let filter_ms = filter_start.elapsed().as_millis();

    hop_durations_us.sort_unstable();
    let p50_us = hop_durations_us[hop_durations_us.len() / 2];
    let p95_us = hop_durations_us[(hop_durations_us.len() * 95) / 100];
    eprintln!(
        "[perf_budgets] 100k virtual axis + NodePool: nodes={}, 50 hops p50={}us p95={}us, filter_cycle={}ms",
        tree.len(),
        p50_us,
        p95_us,
        filter_ms,
    );
    assert!(
        p50_us < 10_000,
        "100k virtual axis scroll hop p50 regressed above 10ms: {p50_us}us",
    );
    assert!(
        p95_us < 25_000,
        "100k virtual axis scroll hop p95 regressed above 25ms: {p95_us}us",
    );
    assert!(
        filter_ms < 250,
        "100k virtual axis filter cycle regressed above 250ms: {filter_ms}ms",
    );
}

#[test]
fn deep_1024_node_tree_incremental_relayout_stays_bounded() {
    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
            s.width = Length::Px(1280.0);
            s.height = Length::Px(800.0);
        }),
    );

    // Build 32 groups x 32 leaf items = 1,057 retained nodes.
    let mut leaves = Vec::with_capacity(1024);
    for group_idx in 0..32usize {
        let group = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Row;
                s.height = Length::Px(24.0);
                s.gap = Length::Px(4.0);
            }),
        );
        tree.append_child(root, group).unwrap();
        for item_idx in 0..32usize {
            let leaf = tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.width = Length::Px(32.0 + ((group_idx + item_idx) % 8) as f32);
                    s.height = Length::Px(20.0);
                }),
            );
            tree.append_child(group, leaf).unwrap();
            leaves.push(leaf);
        }
    }

    let metrics = ViewportMetrics::new([1280.0, 800.0]);
    let full_start = Instant::now();
    tree.layout(LayoutPass::new(metrics).with_text(&mut text, 1.0));
    let full_ms = full_start.elapsed().as_millis();
    assert!(tree.bounds(leaves[1023]).is_some());

    // Measure 50 single-leaf style mutations & incremental relayout passes.
    let mut edit_us = Vec::with_capacity(50);
    for step in 0..50usize {
        let target = leaves[(step * 19) % leaves.len()];
        let next_width = 28.0 + (step % 12) as f32;
        tree.node_mut(target)
            .unwrap()
            .edit_style(|s| s.width = Length::Px(next_width))
            .unwrap();
        tree.mark_dirty(target, DirtyFlags::LAYOUT);

        let started = Instant::now();
        tree.layout(LayoutPass::new(metrics).with_text(&mut text, 1.0));
        edit_us.push(started.elapsed().as_micros());
        assert_eq!(tree.bounds(target).unwrap().width, next_width);
    }

    edit_us.sort_unstable();
    let p50_us = edit_us[edit_us.len() / 2];
    let p95_us = edit_us[(edit_us.len() * 95) / 100];
    eprintln!(
        "[perf_budgets] 1,057-node tree: full_layout={}ms, 50 incremental edits p50={}us p95={}us",
        full_ms, p50_us, p95_us,
    );
    assert!(
        full_ms < 2_000,
        "1,057-node full layout exceeded 2000ms debug ceiling: {full_ms}ms",
    );
    assert!(
        p50_us < 50_000,
        "1,057-node incremental relayout p50 exceeded 50ms debug ceiling: {p50_us}us",
    );
    assert!(
        p95_us < 150_000,
        "1,057-node incremental relayout p95 exceeded 150ms debug ceiling: {p95_us}us",
    );
}

#[test]
fn hot_reload_20_cycles_preserves_topology_within_budget() {
    let make_source = |rev: usize| {
        let pad = 8 + (rev % 8) * 2;
        let radius = 4 + (rev % 6);
        format!(
            r#"@fret(1)
template Main {{
    state count: Int = 7
    state enabled: Bool = true
    col {{
        width: 100%
        height: 100%
        padding: {pad}px
        gap: 8px
        box {{
            key: "card"
            radius: {radius}
            bg: #1e2430
            padding: 12px
            text {{
                key: "counter"
                value: f"Revision {rev} / Count {{count}}"
            }}
        }}
        toggle {{
            key: "switch"
            checked <=> enabled
            box @part(trigger) {{
                width: 36px
                height: 20px
                focusable: true
            }}
        }}
    }}
}}
"#
        )
    };

    let tags = standard_tags();
    let mut ui = FretTester::mount(
        parse_blueprint(&make_source(0)).unwrap(),
        "Main",
        (400.0, 260.0),
        &tags,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let baseline_nodes = ui.tree.len();

    let mut reload_us = Vec::with_capacity(20);
    for rev in 1..=20usize {
        let blueprint = parse_blueprint(&make_source(rev)).unwrap();
        let started = Instant::now();
        ui.reload(blueprint).unwrap();
        ui.pump(Duration::from_millis(16)).unwrap();
        reload_us.push(started.elapsed().as_micros());

        assert_eq!(
            ui.tree.len(),
            baseline_nodes,
            "hot reload cycle {rev} leaked or dropped retained nodes",
        );
    }

    reload_us.sort_unstable();
    let p50_us = reload_us[reload_us.len() / 2];
    let p99_us = reload_us[(reload_us.len() * 99) / 100];
    eprintln!(
        "[perf_budgets] 20 hot-reload cycles: nodes={baseline_nodes}, p50={p50_us}us p99={p99_us}us",
    );
    // Unoptimized debug compilation of standard_tags()+blueprint stays well under 3s even on busy CI runners.
    assert!(
        p99_us < 3_000_000,
        "hot reload cycle p99 exceeded 3000ms debug ceiling: {p99_us}us",
    );
}
