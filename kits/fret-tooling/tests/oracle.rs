use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, UiTree,
    behaviors::{Animation, AnimationIterations},
    diagnostics::WakeSourceKind,
    layout::{LayoutPass, Length, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, DrawCmd, DrawList, QuadDecoration, Rect};
use fret_tooling::oracle::{
    CoverageLimit, FocusBaseline, LayoutInput, LayoutIssueKind, LayoutPolicy, Measurements,
    OracleReport, OracleVerdict, WakeObservation, inspect_focus, inspect_idle, inspect_layout,
    inspect_resting_border, inspect_wake_pair,
};

#[test]
fn wake_inspection_is_read_only_and_attributes_active_animation() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let node = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.clear_dirty();
    tree.set_animation(
        node,
        Some(Animation {
            iterations: AnimationIterations::Infinite,
            ..Animation::default()
        }),
    );
    tree.request_anim_frame(node);
    let active = WakeObservation::capture(&tree, root, true, true);
    assert!(active.sources.iter().any(
        |item| item.source == WakeSourceKind::RepeatingAnimation && item.node_id == Some(node)
    ));
    assert!(tree.has_anim_frame_request());
    assert_eq!(active, WakeObservation::capture(&tree, root, true, true));
    assert!(tree.take_anim_frame_request());
    tree.request_anim_frame(node);
    let repeated = WakeObservation::capture(&tree, root, true, true);
    assert_eq!(inspect_idle(&active, repeated).verdict, OracleVerdict::Fail);

    assert!(tree.pause_animation(node, None));
    assert!(tree.take_anim_frame_request());
    tree.clear_dirty();
    let idle = WakeObservation::capture(&tree, root, false, false);
    assert!(idle.sources.is_empty(), "{idle:?}");
    let mut report = OracleReport::default();
    inspect_wake_pair(&mut report, active, &idle, idle.clone());
    assert_eq!(report.verdict, OracleVerdict::Pass);
    assert!(!report.cannot_satisfy_constraints);

    inspect_wake_pair(&mut report, idle.clone(), &idle, idle.clone());
    assert!(report.failed() && report.cannot_satisfy_constraints);
    let serialized = serde_json::to_value(&report).unwrap();
    assert_eq!(serialized["schema_version"], 1);
    assert_eq!(
        serde_json::from_value::<OracleReport>(serialized).unwrap(),
        report
    );
}

fn sized(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
    })
}

#[test]
fn persistent_motion_and_layout_feedback_block_idle_without_explicit_requests() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, sized(100.0, 100.0));
    tree.clear_dirty();
    let busy = WakeObservation::capture(&tree, root, true, true);
    let feedback = WakeObservation::capture(&tree, root, false, false).with_layout_feedback(true);
    assert!(busy.sources.is_empty());
    assert!(!feedback.is_quiet());
    assert_eq!(
        inspect_idle(&busy, busy.clone()).verdict,
        OracleVerdict::Fail
    );
    assert_eq!(
        inspect_idle(&feedback, feedback.clone()).verdict,
        OracleVerdict::Fail
    );
    let quiet = WakeObservation::capture(&tree, root, false, false);
    assert_eq!(inspect_idle(&feedback, quiet).verdict, OracleVerdict::Pass);
}

#[test]
fn clipping_a_retained_exit_is_not_a_settled_layout_failure() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        sized(60.0, 60.0).with(|style| style.clip_children = true),
    );
    let retiring = tree
        .spawn_child(
            root,
            NodeKind::Box,
            sized(120.0, 40.0).with(|style| style.flex_shrink = 0.0),
        )
        .unwrap();
    let viewport = ViewportMetrics::new([60.0, 60.0]);
    tree.layout(LayoutPass::new(viewport).for_root(root, RootSizing::Surface));
    let inspect = |tree: &UiTree| {
        inspect_layout(LayoutInput {
            tree,
            root,
            source: None,
            text: &mut TextLayoutCache::new(),
            root_font_size: viewport.root_font_size,
            scale_factor: 1.0,
            text_scale: 1.0,
            policy: LayoutPolicy::AllBoxes,
        })
        .issues
        .into_iter()
        .find(|issue| {
            issue.node == retiring && matches!(issue.kind, LayoutIssueKind::ChildOverflow { .. })
        })
        .unwrap()
        .finding
    };
    assert_eq!(inspect(&tree).verdict, OracleVerdict::Fail);
    tree.set_exit_animation(
        retiring,
        Some(std::sync::Arc::new(Animation {
            duration: 4.0,
            ..Animation::default()
        })),
    );
    assert!(tree.start_branch_exit(retiring));
    assert!(tree.tick_animations(0.016 * 120.0));
    tree.clear_dirty();
    let sample = WakeObservation::capture(&tree, root, true, true);
    assert_eq!(
        inspect_idle(&sample, sample.clone()).verdict,
        OracleVerdict::NeedsReview
    );
    let finding = inspect(&tree);
    assert_eq!(finding.verdict, OracleVerdict::NeedsReview);
    assert_eq!(finding.coverage_limit, Some(CoverageLimit::UnsettledMotion));
}

fn focus_fixture() -> (UiTree, NodeId, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, sized(100.0, 100.0));
    let clip = tree
        .spawn_child(
            root,
            NodeKind::Box,
            sized(30.0, 30.0).with(|style| {
                style.clip_children = true;
            }),
        )
        .unwrap();
    let group = tree
        .spawn_child(clip, NodeKind::Box, sized(30.0, 30.0))
        .unwrap();
    let editor = tree
        .spawn_child(
            group,
            NodeKind::Box,
            sized(20.0, 20.0).with(|style| {
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([100.0, 100.0])).for_root(root, RootSizing::Surface),
    );
    (tree, root, group, editor)
}

#[test]
fn focus_within_ring_crosses_ancestor_clip_but_stops_at_surface() {
    let (mut tree, root, group, editor) = focus_fixture();
    let baseline = FocusBaseline::capture(&tree, tree.node_ids());
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.focus_visible());
    tree.node_mut(group)
        .unwrap()
        .edit_style(|style| {
            style.decoration = Some(QuadDecoration {
                ring_width: 3.0,
                ring_color: Color::WHITE,
                ..Default::default()
            });
        })
        .unwrap();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    assert!(paint.inspect_paint_bounds(tree.id(), root).is_none());
    paint.enable_damage_tracking();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    assert!(size_of::<DrawCmd>() <= 64);
    assert!(
        paint
            .inspect_paint_bounds(tree.id(), root)
            .unwrap()
            .any(|(id, bounds)| id == group && bounds.is_some())
    );
    let surface = Rect::new(0.0, 0.0, 100.0, 100.0);
    let finding = inspect_focus(&tree, root, surface, &baseline, &paint, Color::BLACK).unwrap();
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert_eq!(finding.node_id, Some(editor));
    let Measurements::Focus {
        indicator_node_id,
        visible_bounds: Some(bounds),
        ..
    } = finding.measurements
    else {
        panic!("expected visible focus bounds");
    };
    assert_eq!(indicator_node_id, Some(group));
    assert!(bounds.x + bounds.width > 30.0);
    let clipped_surface = Rect::new(0.0, 0.0, 30.0, 30.0);
    let clipped = inspect_focus(
        &tree,
        root,
        clipped_surface,
        &baseline,
        &paint,
        Color::BLACK,
    )
    .unwrap();
    assert_eq!(clipped.verdict, OracleVerdict::Fail, "{clipped:?}");
}

#[test]
fn a_focus_ring_can_change_only_its_negative_offset() {
    let (mut tree, root, _, editor) = focus_fixture();
    let set_offset = |tree: &mut UiTree, ring_offset| {
        tree.node_mut(editor)
            .unwrap()
            .edit_style(|style| {
                style.decoration = Some(QuadDecoration {
                    ring_width: 2.0,
                    ring_color: Color::WHITE,
                    ring_offset,
                    ..Default::default()
                });
            })
            .unwrap();
    };
    set_offset(&mut tree, 0.0);
    let baseline = FocusBaseline::capture(&tree, tree.node_ids());
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    set_offset(&mut tree, -2.0);
    let finding = inspect_focus(
        &tree,
        root,
        Rect::new(0.0, 0.0, 100.0, 100.0),
        &baseline,
        &PaintCache::new(),
        Color::BLACK,
    )
    .unwrap();
    assert_eq!(finding.verdict, OracleVerdict::Pass);
    let Measurements::Focus { visible_bounds, .. } = finding.measurements else {
        panic!("expected inset ring geometry");
    };
    assert_eq!(visible_bounds, tree.visual_bounds(editor));
}

#[test]
fn app_resting_border_uses_linear_compositing_and_its_own_range() {
    let mut tree = UiTree::new();
    let node = tree.spawn(
        NodeKind::Box,
        sized(50.0, 30.0).with(|style| {
            style.background = Color::BLACK;
            style.border_width = 1.0;
            style.border_color = Color::from_linear(0.5, 0.5, 0.5, 0.05);
        }),
    );
    let finding = inspect_resting_border(&tree, node, Color::TRANSPARENT).unwrap();
    assert_eq!(finding.verdict, OracleVerdict::Pass);
    assert!(
        matches!(finding.measurements, Measurements::Contrast { ratio: Some(ratio), .. } if (ratio - 1.5).abs() < 0.001)
    );
    tree.node_mut(node)
        .unwrap()
        .edit_style(|style| style.border_color = Color::WHITE)
        .unwrap();
    assert_eq!(
        inspect_resting_border(&tree, node, Color::TRANSPARENT)
            .unwrap()
            .verdict,
        OracleVerdict::Fail
    );
}
