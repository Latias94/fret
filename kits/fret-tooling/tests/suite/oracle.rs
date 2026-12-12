use fret_core::{
    EditMode, FocusMode, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PseudoState,
    SeatId, Transform2d, UiTree, UiValue,
    behaviors::{Animation, AnimationIterations, Layer, LayerKind, PortalClip, PortalModal},
    diagnostics::WakeSourceKind,
    layout::{FlexDirection, LayoutPass, Length, Overflow, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{
    BorderWidths, ClipShape, Color, Corners, DrawCmd, DrawList, QuadDecoration, QuadPaint, Rect,
};
use fret_tooling::oracle::{
    CoverageLimit, FocusBaseline, LayoutInput, LayoutInspection, LayoutIssueKind, LayoutPolicy,
    Measurements, MixedChannelScrubObservation, ModalExitProbe, OracleFinding, OracleReport,
    OracleStatus, OracleVerdict, ProportionalLockObservation, TextScaleSample, ValidationCue,
    ValidationFrame, WakeObservation, inspect_focus, inspect_high_contrast_disabled, inspect_idle,
    inspect_layout, inspect_mixed_channel_step, inspect_proportional_lock, inspect_resting_border,
    inspect_stale_modal_backdrop, inspect_text_scale, inspect_text_scale_glyph_coverage,
    inspect_text_scale_overlay_focus, inspect_text_scale_overlay_tail_glyphs,
    inspect_validation_persistence, inspect_wake_pair,
};

#[test]
fn high_contrast_disabled_state_requires_a_visible_change() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, sized(80.0, 32.0));
    tree.set_pseudo_state(node, PseudoState::DISABLED, true);
    assert_eq!(tree.style(node).unwrap().opacity, 1.0);

    // Samples from the border, fill, text and transparent margin, respectively.
    let enabled = [[255; 4], [0, 0, 0, 255], [255; 4], [0; 4]];
    let mut disabled = enabled;
    disabled[3] = [255, 255, 255, 0];
    let failed = inspect_high_contrast_disabled(&tree, node, 1.0, &enabled, &disabled);
    assert_eq!(failed.verdict, OracleVerdict::Fail);
    assert_eq!(failed.status, OracleStatus::Enforced);
    assert_eq!(failed.node_id, Some(node));

    for (index, ink) in [[0, 0, 0, 255], [40, 40, 40, 255], [180, 180, 180, 255]]
        .into_iter()
        .enumerate()
    {
        let mut disabled = enabled;
        disabled[index] = ink;
        let pass = inspect_high_contrast_disabled(&tree, node, 1.0, &enabled, &disabled);
        assert_eq!(pass.verdict, OracleVerdict::Pass, "{pass:?}");
    }

    tree.set_pseudo_state(node, PseudoState::DISABLED, false);
    let failed = inspect_high_contrast_disabled(&tree, node, 1.0, &enabled, &[[0; 4]; 4]);
    assert_eq!(failed.verdict, OracleVerdict::Fail);
}

#[test]
fn high_contrast_disabled_rejects_fading_but_accepts_a_dashed_edge_at_equal_opacity() {
    let mut tree = UiTree::new();
    let node = tree.spawn(NodeKind::Box, sized(80.0, 32.0));
    tree.set_pseudo_state(node, PseudoState::DISABLED, true);
    let white = [255; 4];
    let black = [0, 0, 0, 255];
    let enabled = [white, white, white, white, black, white];
    let gray = [188, 188, 188, 255];
    let faded = [gray, gray, gray, gray, black, gray];
    assert!(
        tree.node_mut(node)
            .unwrap()
            .apply_property("opacity", &0.5.into())
    );
    let finding = inspect_high_contrast_disabled(&tree, node, 1.0, &enabled, &faded);
    assert_eq!(finding.verdict, OracleVerdict::Fail);
    assert_eq!(
        finding.measurements,
        Measurements::Constraints {
            guards: vec!["disabled_samples_require_equal_opacity".into()],
        }
    );

    let mut disabled = tree.node_mut(node).unwrap();
    assert!(disabled.apply_property("opacity", &1.0.into()));
    assert!(disabled.apply_property("border-style", &"dashed".into()));
    let dashed = [white, black, white, black, black, white];
    let finding = inspect_high_contrast_disabled(&tree, node, 1.0, &enabled, &dashed);
    assert_eq!(finding.verdict, OracleVerdict::Pass);
}

#[test]
fn mixed_channel_step_checks_both_the_proposal_and_the_host_result() {
    let mut observation = MixedChannelScrubObservation {
        initial_values: vec![2.0, 5.0],
        edited_values: vec![3.0, 6.0],
        expected_delta: Some(1.0),
        expected_scale: None,
        tolerance: 0.0,
    };
    let delta = EditMode::RelativeDelta(1.0);
    let pass = inspect_mixed_channel_step(&observation, &delta, None, None);
    assert_eq!(pass.rule_id, "mixed-channel-scrub");
    assert_eq!(pass.verdict, OracleVerdict::Pass);

    for mode in [EditMode::Absolute(3.0.into()), EditMode::RelativeDelta(2.0)] {
        let failed = inspect_mixed_channel_step(&observation, &mode, None, None);
        assert_eq!(failed.verdict, OracleVerdict::Fail);
        assert_eq!(failed.status, OracleStatus::Enforced);
    }

    observation.edited_values = vec![3.0, 3.0];
    let failed = inspect_mixed_channel_step(&observation, &delta, None, None);
    assert_eq!(failed.verdict, OracleVerdict::Fail);
}

#[test]
fn proportional_lock_checks_pending_truth_and_rolls_back_every_axis_on_rejection() {
    let initial = [2.0, 5.0, 0.0, -3.0];
    let preview = [4.0, 10.0, 0.0, -6.0];
    for axes in 2..=4 {
        let initial = &initial[..axes];
        let preview = &preview[..axes];
        let observation = ProportionalLockObservation {
            initial_values: initial,
            preview_values: preview,
            accepted_while_pending: initial,
            displayed_after_rejection: initial,
            accepted_after_rejection: initial,
            expected_ratio: 2.0,
            tolerance: 0.0,
        };
        let pass = inspect_proportional_lock(&observation, None, None);
        assert_eq!(pass.rule_id, "mixed-channel-scrub");
        assert_eq!(pass.verdict, OracleVerdict::Pass, "{axes} axes: {pass:?}");

        let mut partial = initial.to_vec();
        partial[0] = preview[0];
        for broken in [
            ProportionalLockObservation {
                preview_values: &partial,
                ..observation
            },
            ProportionalLockObservation {
                accepted_while_pending: &partial,
                ..observation
            },
            ProportionalLockObservation {
                displayed_after_rejection: &partial,
                ..observation
            },
            ProportionalLockObservation {
                accepted_after_rejection: &partial,
                ..observation
            },
        ] {
            let failed = inspect_proportional_lock(&broken, None, None);
            assert_eq!(
                failed.verdict,
                OracleVerdict::Fail,
                "{axes} axes: {broken:?}"
            );
            assert_eq!(failed.status, OracleStatus::Enforced);
        }
    }
}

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

fn inspect_contents_fixture(nodes: &str) -> (UiTree, NodeId, LayoutInspection) {
    let source =
        format!("@fret(1)\nexport component App() {{ col(w: 80dp, h: 50dp) {{ {nodes} }} }}\n");
    let module = fret_data::parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let root = module
        .mount(&mut tree, &mut store, "App", Default::default())
        .unwrap()
        .root();
    let mut text = TextLayoutCache::new();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([80.0, 50.0])).for_root(root, RootSizing::Surface),
    );
    let result = inspect_layout(LayoutInput {
        tree: &tree,
        root,
        source: None,
        text: &mut text,
        text_scale: 1.0,
        policy: LayoutPolicy::AllBoxes,
    });
    (tree, root, result)
}

#[test]
fn layout_oracle_skips_the_boxless_contents_wrapper() {
    let (tree, root, result) = inspect_contents_fixture(
        "col(key: \"wrapper\", display: .contents) { frame(w: 12dp, h: 10dp) }",
    );
    let wrapper = tree.find_by_key(root, "wrapper").unwrap();
    assert!(tree.layout_box_model(wrapper).is_none());
    assert!(result.nodes.iter().any(|node| node.node == wrapper));
    assert!(result.issues.is_empty(), "{:#?}", result.issues);
}

#[test]
fn layout_oracle_reports_a_real_zero_size_box() {
    let (tree, root, result) = inspect_contents_fixture("col(key: \"empty\", w: 12dp, h: .fit)");
    let empty = tree.find_by_key(root, "empty").unwrap();
    assert_eq!(tree.layout_box_model(empty).unwrap().border.height, 0.0);
    assert!(
        result
            .issues
            .iter()
            .any(|issue| issue.node == empty && issue.kind == LayoutIssueKind::ZeroHeight),
        "{:#?}",
        result.issues
    );
}

#[test]
fn layout_oracle_reports_a_zero_size_child_inside_contents() {
    let (tree, root, result) = inspect_contents_fixture(
        "col(key: \"wrapper\", display: .contents) { col(key: \"empty\", w: 12dp, h: .fit) }",
    );
    let wrapper = tree.find_by_key(root, "wrapper").unwrap();
    let empty = tree.find_by_key(wrapper, "empty").unwrap();
    assert!(tree.layout_box_model(wrapper).is_none());
    assert_eq!(tree.layout_box_model(empty).unwrap().border.height, 0.0);
    assert!(!result.issues.iter().any(|issue| issue.node == wrapper));
    assert!(
        result
            .issues
            .iter()
            .any(|issue| issue.node == empty && issue.kind == LayoutIssueKind::ZeroHeight),
        "{:#?}",
        result.issues
    );
}

#[test]
fn layout_oracle_checks_resolved_theme_typography() {
    let blueprint = fret_data::parse_blueprint(
        r#"@fret(1)
tokens Metrics {
    body: TextStyle = { font_size: 0.5rem, line_height: 1.0x }
}

theme large for Metrics {
    body = { font_size: 1rem, line_height: 1.4x }
}

component Caption() {
    col(text_style: $Metrics.body) {
        text("16 ms", w: 30dp, h: 12dp, selectable: false)
    }
}

export component Normal() { Caption() }
export component Large() { frame @theme(apply: large) { Caption() } }
"#,
    )
    .unwrap();
    let compiled = blueprint.compile(&[]).unwrap();
    let viewport = ViewportMetrics::new([100.0, 60.0]);
    for (entry, truncated) in [("Normal", false), ("Large", true)] {
        let mut tree = UiTree::new();
        let mut store = fret_data::DataStore::new();
        let mount = compiled
            .mount(&mut tree, &mut store, entry, Default::default())
            .unwrap();
        let root = mount.root();
        let mut text = TextLayoutCache::new();
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../../fret-test/tests/fixtures/FiraMono-subset.ttf"
            )) > 0
        );
        tree.layout(
            LayoutPass::new(viewport)
                .for_root(root, RootSizing::Surface)
                .with_text(&mut text, 1.0),
        );
        let inspection = inspect_layout(LayoutInput {
            tree: &tree,
            root,
            source: None,
            text: &mut text,
            text_scale: 1.0,
            policy: LayoutPolicy::Preview,
        });
        assert_eq!(
            inspection.issues.iter().any(|issue| {
                matches!(issue.kind, LayoutIssueKind::TextTruncation)
                    && issue.finding.verdict == OracleVerdict::Fail
            }),
            truncated,
            "{entry}: {:?}",
            inspection.issues,
        );
    }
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
                "../../../fret-test/tests/fixtures/FiraMono-subset.ttf"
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
                "../../../fret-test/tests/fixtures/FiraMono-subset.ttf"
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

#[test]
fn scaled_overlay_glyph_coverage_measures_clipped_ink_in_a_reached_item() {
    let capture = |font_size, clip_height| {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, sized(160.0, 100.0));
        let overlay = tree
            .spawn_child(root, NodeKind::Box, sized(150.0, 90.0))
            .unwrap();
        let row = tree
            .spawn_child(
                overlay,
                NodeKind::Box,
                sized(120.0, clip_height).with(|style| {
                    style.overflow_y = Overflow::Clip;
                }),
            )
            .unwrap();
        let label = tree
            .spawn_child(
                row,
                NodeKind::Text("Ag".into()),
                sized(100.0, 44.0).with(|style| {
                    style.flex_shrink = 0.0;
                    style.text_color = Color::WHITE;
                }),
            )
            .unwrap();
        assert!(
            tree.node_mut(label)
                .unwrap()
                .apply_property("font-size", &UiValue::Length(Length::Rem(0.75)))
        );
        tree.open_layer(root, Layer::new(overlay, LayerKind::Popover))
            .unwrap();
        let mut viewport = ViewportMetrics::new([160.0, 100.0]);
        viewport.root_font_size = font_size;
        let mut text = TextLayoutCache::new();
        assert!(
            text.register_font_bytes(include_bytes!(
                "../../../fret-test/tests/fixtures/FiraMono-subset.ttf"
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
        let sample = TextScaleSample::capture(&tree, root, &mut text, &draw, font_size, 1.0);
        (sample, tree, row)
    };
    let (baseline, ..) = capture(16.0, 16.0);
    let (healthy, healthy_tree, healthy_row) = capture(32.0, 40.0);
    let (clipped, clipped_tree, clipped_row) = capture(32.0, 16.0);
    assert_eq!(
        inspect_text_scale_glyph_coverage(&baseline, &healthy).verdict,
        OracleVerdict::Pass
    );
    let finding = inspect_text_scale(&baseline, &clipped, 0);
    assert_eq!(finding.verdict, OracleVerdict::Fail, "{finding:?}");
    assert_eq!(finding.rule_id, "text-scale-2x-glyph-coverage");
    assert_eq!(
        inspect_text_scale_overlay_tail_glyphs(&healthy_tree, &healthy, healthy_row).verdict,
        OracleVerdict::Pass
    );
    let tail = inspect_text_scale_overlay_tail_glyphs(&clipped_tree, &clipped, clipped_row);
    assert_eq!(tail.verdict, OracleVerdict::Fail, "{tail:?}");
    assert!(matches!(
        tail.measurements,
        Measurements::GlyphCoverage {
            sampled_glyphs: 2,
            clipped_glyphs: 1..=2,
            ..
        }
    ));
}

#[test]
fn modal_exit_detects_a_blocking_layer_and_passes_after_close_or_unmount() {
    let (mut tree, root, _, opener) = focus_fixture();
    let modal = tree
        .spawn_child(root, NodeKind::Box, sized(80.0, 40.0))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let layout = |tree: &mut UiTree, text: &mut TextLayoutCache| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([220.0, 120.0])).with_text(text, 1.0));
    };
    let layer = Layer::new(modal, LayerKind::Modal).with(|layer| layer.anchor = Some(opener));
    layout(&mut tree, &mut text);
    assert!(tree.set_focus_in(root, opener));
    let bounds = tree.visual_bounds(opener).unwrap();
    let probe = ModalExitProbe {
        seat: SeatId::PRIMARY,
        target: opener,
        point: [bounds.x + 8.0, bounds.y + 8.0],
    };
    tree.open_layer(root, layer).unwrap();
    layout(&mut tree, &mut text);
    let stale = inspect_stale_modal_backdrop(&tree, root, modal, probe);
    assert_eq!(stale.verdict, OracleVerdict::Fail);
    assert!(
        matches!(stale.measurements, Measurements::Constraints { guards }
        if guards.iter().any(|guard| guard == "modal_focus_scope_remains_active")
        && guards.iter().any(|guard| guard == "backdrop_intercepts_pointer"))
    );
    assert!(tree.close_layer(modal));
    layout(&mut tree, &mut text);
    let closed = inspect_stale_modal_backdrop(&tree, root, modal, probe);
    assert_eq!(closed.verdict, OracleVerdict::Pass, "{closed:?}");
    tree.open_layer(root, layer).unwrap();
    assert!(tree.remove_subtree(modal));
    layout(&mut tree, &mut text);
    let unmounted = inspect_stale_modal_backdrop(&tree, root, modal, probe);
    assert_eq!(unmounted.verdict, OracleVerdict::Pass, "{unmounted:?}");
}

#[test]
fn validation_frame_checks_error_ink_and_accessibility_through_blur() {
    use fret_core::semantics::{SemanticsFlags, SemanticsNode, SemanticsProperties, SemanticsRole};
    let mut tree = UiTree::new();
    let surface = Rect::new(0.0, 0.0, 160.0, 100.0);
    let root = tree.spawn(NodeKind::Box, sized(surface.width, surface.height));
    let field = tree
        .spawn_child(
            root,
            NodeKind::Box,
            sized(90.0, 28.0).with(|style| style.focus_mode = FocusMode::All),
        )
        .unwrap();
    let marker = tree
        .spawn_child(root, NodeKind::Box, sized(16.0, 16.0))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    paint.enable_damage_tracking();
    let mut draw = DrawList::new();
    let mut capture = |invalid, focused, shows_cue, relation: bool| {
        let mut props = SemanticsProperties::default();
        props.error_message = relation.then_some(marker);
        let mut sem = SemanticsNode::default();
        sem.role = SemanticsRole::TextInput;
        sem.label = Some("Email".into());
        sem.flags.set(SemanticsFlags::INVALID, invalid);
        sem.properties = Some(std::sync::Arc::new(props));
        tree.node_mut(field)
            .unwrap()
            .set_semantics(Some(sem))
            .unwrap();
        tree.node_mut(marker)
            .unwrap()
            .edit_style(|style| {
                style.background = if shows_cue {
                    Color::from_srgb8(200, 0, 0, 255)
                } else {
                    Color::TRANSPARENT
                };
            })
            .unwrap();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([160.0, 100.0])).with_text(&mut text, 1.0),
        );
        if focused {
            assert!(tree.set_focus_in(root, field));
        } else {
            tree.clear_focus_for_seat(SeatId::PRIMARY);
        }
        extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draw);
        ValidationFrame::capture(
            &tree,
            root,
            surface,
            field,
            ValidationCue::Marker(marker),
            &draw,
            &paint,
        )
    };
    let valid = capture(false, false, false, false);
    let focused = capture(true, true, true, true);
    let blurred = capture(true, false, true, true);
    let lost_visual = capture(true, false, false, true);
    let lost_relation = capture(true, false, true, false);
    let fixed = capture(false, false, false, false);
    let pass =
        inspect_validation_persistence(&tree, [valid, focused, blurred, fixed], Some(marker));
    assert_eq!(pass.verdict, OracleVerdict::Pass, "{pass:?}");
    for (blur, reason) in [
        (lost_visual, "invalid_blurred_invalid_paint_mismatch"),
        (lost_relation, "invalid_blurred_error_relation_mismatch"),
    ] {
        let failure = inspect_validation_persistence(&tree, [valid, focused, blur, fixed], None);
        assert_eq!(failure.verdict, OracleVerdict::Fail, "{failure:?}");
        assert!(
            matches!(failure.measurements, Measurements::Constraints { guards } if guards == [reason])
        );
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
fn text_scale_overlay_focus_distinguishes_missing_complete_and_partial_rings() {
    let (mut tree, root, _, editor) = focus_fixture();
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| {
            style.padding.left = Some(Length::Px(12.0));
            style.padding.top = Length::Px(12.0);
        })
        .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([100.0, 100.0])).for_root(root, RootSizing::Surface),
    );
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

    let surface = Rect::new(0.0, 0.0, 100.0, 100.0);
    let editor_bounds = tree.visual_bounds(editor).unwrap();
    let paint = PaintCache::new();
    let mut resting = DrawList::new();
    resting.push_quad(
        editor_bounds,
        Color::from_srgb8(24, 24, 28, 255),
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );

    let missing = inspect_text_scale_overlay_focus(
        &tree,
        root,
        surface,
        &resting,
        &resting,
        &paint,
        Color::BLACK,
    );
    assert_eq!(missing.verdict, OracleVerdict::Fail, "{missing:?}");

    let ring = |clip: Option<Rect>| {
        let mut focused = DrawList::new();
        if let Some(clip) = clip {
            focused.push(DrawCmd::PushClip(ClipShape::rect(clip)));
        }
        let decoration = focused.push_decoration(&QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE,
            ..Default::default()
        });
        focused.push_quad(
            editor_bounds,
            Color::from_srgb8(24, 24, 28, 255),
            BorderWidths::default(),
            1.0,
            QuadPaint {
                border_color: Color::TRANSPARENT,
                corners: Corners::all(2.0),
                decoration: Some(decoration),
            },
        );
        if clip.is_some() {
            focused.push(DrawCmd::PopClip);
        }
        focused
    };

    let complete_draw = ring(None);
    let complete = inspect_text_scale_overlay_focus(
        &tree,
        root,
        surface,
        &resting,
        &complete_draw,
        &paint,
        Color::BLACK,
    );
    assert_eq!(complete.verdict, OracleVerdict::Pass, "{complete:?}");

    let partial_draw = ring(Some(Rect::new(
        editor_bounds.x - 1.0,
        editor_bounds.y - 1.0,
        editor_bounds.width * 0.5 + 1.0,
        editor_bounds.height + 2.0,
    )));
    let partial = inspect_text_scale_overlay_focus(
        &tree,
        root,
        surface,
        &resting,
        &partial_draw,
        &paint,
        Color::BLACK,
    );
    assert_eq!(partial.verdict, OracleVerdict::Fail, "{partial:?}");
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
