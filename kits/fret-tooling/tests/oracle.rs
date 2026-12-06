use fret_core::{
    FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, SeatId, Transform2d,
    UiTree, UiValue,
    behaviors::{Animation, AnimationIterations, Layer, LayerKind, PortalClip, PortalModal},
    diagnostics::WakeSourceKind,
    layout::{FlexDirection, LayoutPass, Length, Overflow, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, DrawCmd, DrawList, QuadDecoration, Rect};
use fret_tooling::oracle::{
    CoverageLimit, FocusBaseline, LayoutInput, LayoutIssueKind, LayoutPolicy, Measurements,
    OracleFinding, OracleReport, OracleVerdict, TextScaleSample, WakeObservation, inspect_focus,
    inspect_idle, inspect_layout, inspect_resting_border, inspect_text_scale, inspect_wake_pair,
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

#[test]
fn double_text_scale_checks_each_equal_sized_label() {
    let sample = |root_font_size, second_font_size| {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, sized(200.0, 80.0));
        for font_size in [Some(Length::Rem(0.75)), second_font_size] {
            let label = tree
                .spawn_child(
                    root,
                    NodeKind::Text("A".into()),
                    sized(80.0, 40.0).with(|style| style.text_color = Color::WHITE),
                )
                .unwrap();
            let mut label = tree.node_mut(label).unwrap();
            if let Some(size) = font_size {
                assert!(label.apply_property("font-size", &UiValue::Length(size)));
            } else {
                assert!(label.apply_property("opacity", &UiValue::F64(0.0)));
            }
        }
        let mut viewport = ViewportMetrics::new([200.0, 80.0]);
        viewport.root_font_size = root_font_size;
        let mut text = TextLayoutCache::new();
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../fret-test/tests/fixtures/FiraMono-subset.ttf"
            )) > 0
        );
        tree.layout(
            LayoutPass::new(viewport)
                .with_text(&mut text, 1.0)
                .for_root(root, RootSizing::Surface),
        );
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        TextScaleSample::capture(&tree, root, &mut text, &draw, root_font_size, 1.0)
    };
    let baseline = sample(16.0, Some(Length::Rem(0.75)));
    for (second_size, expected) in [
        (Some(Length::Rem(0.75)), OracleVerdict::Pass),
        (Some(Length::Px(12.0)), OracleVerdict::Fail),
        (Some(Length::Rem(0.375)), OracleVerdict::Fail),
        (None, OracleVerdict::Fail),
    ] {
        let finding = inspect_text_scale(&baseline, &sample(32.0, second_size), 0);
        assert_eq!(finding.verdict, expected, "{second_size:?}: {finding:?}");
    }
}

#[test]
fn double_text_scale_fails_when_an_ancestor_scrolls_one_label_out_of_view() {
    let sample = |root_font_size, scroll_offset| {
        let mut tree = UiTree::new();
        // Allocate different node IDs at the two scales while keeping their paths.
        if root_font_size > 16.0 {
            tree.spawn(NodeKind::Box, NodeStyle::default());
        }
        let surface = Rect::new(0.0, 0.0, 200.0, 200.0);
        let root = tree.spawn(
            NodeKind::Box,
            sized(surface.width, surface.height)
                .with(|style| style.flex_direction = FlexDirection::Row),
        );
        let scroller = tree
            .spawn_child(
                root,
                NodeKind::Box,
                sized(80.0, 44.0).with(|style| {
                    style.flex_direction = FlexDirection::Column;
                    style.overflow_y = Overflow::Scroll;
                    style.margin.top = Length::Px(120.0);
                }),
            )
            .unwrap();
        let mut label = |parent, content: &str| {
            let node = tree
                .spawn_child(
                    parent,
                    NodeKind::Text(content.into()),
                    sized(80.0, 40.0).with(|style| {
                        style.flex_shrink = 0.0;
                        style.text_color = Color::WHITE;
                    }),
                )
                .unwrap();
            let font_size = UiValue::Length(Length::Rem(0.75));
            assert!(
                tree.node_mut(node)
                    .unwrap()
                    .apply_property("font-size", &font_size)
            );
            node
        };
        let first = label(scroller, "A");
        let second = label(root, "AA");
        tree.spawn_child(
            scroller,
            NodeKind::Box,
            sized(80.0, 100.0).with(|style| style.flex_shrink = 0.0),
        )
        .unwrap();
        let mut viewport = ViewportMetrics::new([surface.width, surface.height]);
        viewport.root_font_size = root_font_size;
        let mut text = TextLayoutCache::new();
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../fret-test/tests/fixtures/FiraMono-subset.ttf"
            )) > 0
        );
        tree.layout(
            LayoutPass::new(viewport)
                .with_text(&mut text, 1.0)
                .for_root(root, RootSizing::Surface),
        );
        if scroll_offset > 0.0 {
            assert!(tree.set_scroll_offset(scroller, [0.0, scroll_offset]));
            let first = tree.visual_bounds(first).unwrap();
            assert_eq!(first.intersection(surface), Some(first));
            assert!(
                first
                    .intersection(tree.visual_bounds(scroller).unwrap())
                    .is_none()
            );
        }
        assert!(
            tree.visual_bounds(first)
                .unwrap()
                .intersection(tree.visual_bounds(second).unwrap())
                .is_none()
        );
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            root,
            &mut text,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        let glyph_count = if scroll_offset == 96.0 { 2 } else { 3 };
        assert_eq!(draw.glyphs().len(), glyph_count);
        assert!(
            draw.glyphs()
                .iter()
                .all(|glyph| glyph.key == draw.glyphs()[0].key)
        );
        (
            TextScaleSample::capture(&tree, root, &mut text, &draw, root_font_size, 1.0),
            first,
        )
    };
    let (baseline, first) = sample(16.0, 0.0);
    let (unclipped, first_scaled) = sample(32.0, 0.0);
    assert_ne!(first, first_scaled);
    assert_eq!(
        inspect_text_scale(&baseline, &unclipped, 0).verdict,
        OracleVerdict::Pass
    );
    // A conservatively emitted run and a culled run must both fail.
    let clipped_samples = [sample(32.0, 60.0), sample(32.0, 96.0)];
    for (clipped, _) in clipped_samples {
        let finding = inspect_text_scale(&baseline, &clipped, 0);
        assert_eq!(finding.verdict, OracleVerdict::Fail, "{finding:?}");
        assert_eq!(finding.node_id, Some(first));
        assert!(matches!(
            finding.measurements,
            Measurements::TextScalePair { physical_ppem, expected_sizes: 2, layout_failures: 0, .. }
                if physical_ppem == [[12.0, 24.0]]
        ));
    }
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
    let (finding, bounds) = focus_ring_offset_change(0.0, -2.0, 1.0);
    assert_eq!(finding.verdict, OracleVerdict::Pass);
    let Measurements::Focus { visible_bounds, .. } = finding.measurements else {
        panic!("expected inset ring geometry");
    };
    assert_eq!(visible_bounds, bounds);
}

#[test]
fn focus_ring_offsets_that_snap_to_the_same_pixels_do_not_change_paint() {
    let (finding, _) = focus_ring_offset_change(-1.1, -1.2, 1.0);
    assert_eq!(finding.verdict, OracleVerdict::Fail, "{finding:?}");
    let (finding, _) = focus_ring_offset_change(-1.1, -1.2, 4.0);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
}

#[test]
fn focus_ring_offset_changes_physical_pixels_in_a_scaled_local_portal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, sized(240.0, 200.0));
    let panel = tree
        .spawn_child(root, NodeKind::Box, sized(60.0, 50.0))
        .unwrap();
    tree.node_mut(panel)
        .unwrap()
        .set_transform(Transform2d {
            scale: [4.0; 2],
            origin: [0.0; 2],
            ..Default::default()
        })
        .unwrap();
    let portal = tree
        .spawn_child(root, NodeKind::Box, sized(25.0, 25.0))
        .unwrap();
    let editor = tree
        .spawn_child(
            portal,
            NodeKind::Box,
            sized(20.0, 20.0).with(|style| style.focus_mode = FocusMode::All),
        )
        .unwrap();
    let viewport = ViewportMetrics::new([240.0, 200.0]);
    let layout = LayoutPass::new(viewport).for_root(root, RootSizing::Surface);
    tree.layout(layout);
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Panel, PortalModal::Local)
        .unwrap();
    let anchor = tree
        .register_domain_hit(
            host,
            panel,
            UiValue::U64(1),
            1,
            Rect::new(5.0, 5.0, 1.0, 1.0),
        )
        .unwrap();
    tree.open_portal(
        host,
        Layer::new(portal, LayerKind::Persistent),
        None,
        Some(&anchor.hit()),
        SeatId::PRIMARY,
    )
    .unwrap();
    tree.layout(LayoutPass::new(viewport).for_root(root, RootSizing::Surface));
    let bounds = tree.visual_bounds(editor).unwrap();
    assert_eq!([bounds.width, bounds.height], [80.0; 2]);
    set_focus_ring_offset(&mut tree, editor, -1.1);
    let baseline = FocusBaseline::capture_with_dpi(&tree, tree.node_ids(), 1.0);
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert!(tree.navigate_focus_for_seat(root, SeatId::PRIMARY, editor));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.focus_visible());
    set_focus_ring_offset(&mut tree, editor, -1.2);
    let finding = inspect_focus(
        &tree,
        root,
        Rect::new(0.0, 0.0, 240.0, 200.0),
        &baseline,
        &PaintCache::new(),
        Color::BLACK,
    )
    .unwrap();
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert!(
        matches!(
            finding.measurements,
            Measurements::Focus { indicator_node_id: Some(node), visible_bounds: Some(visible), .. }
                if node == editor && visible == Rect::new(bounds.x - 3.0, bounds.y - 3.0, 86.0, 86.0)
        ),
        "{finding:?}"
    );
}

fn set_focus_ring_offset(tree: &mut UiTree, node: NodeId, ring_offset: f32) {
    tree.node_mut(node)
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
}

fn focus_ring_offset_change(rest: f32, focused: f32, dpi: f32) -> (OracleFinding, Option<Rect>) {
    let (mut tree, root, _, editor) = focus_fixture();
    set_focus_ring_offset(&mut tree, editor, rest);
    let baseline = FocusBaseline::capture_with_dpi(&tree, tree.node_ids(), dpi);
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    set_focus_ring_offset(&mut tree, editor, focused);
    let finding = inspect_focus(
        &tree,
        root,
        Rect::new(0.0, 0.0, 100.0, 100.0),
        &baseline,
        &PaintCache::new(),
        Color::BLACK,
    )
    .unwrap();
    (finding, tree.visual_bounds(editor))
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
