use fret_core::{
    ChangeSource, ClipPath, DispatchOptions, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers,
    NodeId, NodeKind, NodeStyle, PathId, PointerFilter, PointerId, PseudoState, RoutingEvent,
    RoutingOutcome, RoutingReason, ScrollCandidate, ScrollDecision, ScrollPhase, SeatId,
    SkippedHit, TransactionId, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    input::PointerPhase,
    layout::{
        Display, FlexDirection, LayoutPass, Length, Overflow, OverscrollBehavior, ViewportMetrics,
    },
};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
    store::InspectedValue,
};
use fret_devtools::{
    DevTools, DevToolsAction, DevToolsParts, DevToolsSkin, DevToolsView, InputDiagnostic,
    LayoutBlame, LayoutIssue, ReactiveEdge, ReactiveEdgeDiagnostic, actions,
};
use fret_render::Rect;

fn size(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    root: NodeId,
    tools: DevTools,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, size(160.0, 120.0));
        let panel = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut store = DataStore::new();
        let module = parse_blueprint(include_str!("fixtures/observatory.fret"))
            .unwrap()
            .compile(DevToolsParts::TAGS)
            .unwrap();
        let skin = DevToolsSkin::new(module, "Observatory", "HierarchyRow", 20.0, 4);
        let mut tools = DevTools::default();
        tools
            .open(&mut tree, &mut store, root, panel, &skin)
            .unwrap();
        tools
            .set_view(&mut tree, &mut store, DevToolsView::Events)
            .unwrap();
        Self {
            tree,
            store,
            root,
            tools,
        }
    }

    fn child(&mut self, parent: NodeId, style: NodeStyle) -> NodeId {
        self.tree.spawn_child(parent, NodeKind::Box, style).unwrap()
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
    }

    fn wheel(&mut self, modifiers: Modifiers) -> bool {
        let event = PointerPhase::Wheel([0.0, 8.0], modifiers).at(PointerId::Mouse, [20.0; 2]);
        self.tree
            .dispatch(self.root, event, Default::default())
            .consumed
    }

    fn sync(&mut self) {
        self.tools
            .sync(&mut self.tree, &mut self.store, &mut [])
            .unwrap();
    }

    fn mount(&mut self, source: &str) -> MountedBlueprint {
        let mount = parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(
                &mut self.tree,
                &mut self.store,
                "Main",
                MountOptions::default(),
            )
            .unwrap();
        self.tree.append_child(self.root, mount.root()).unwrap();
        mount
    }

    fn model(&self, name: &str) -> &UiValue {
        self.store
            .public_value(self.tools.panel_state_path(name).unwrap())
            .unwrap()
    }

    fn latest(&mut self) -> InputDiagnostic<'_> {
        self.sync();
        self.tools
            .input_diagnostics(&self.tree)
            .next_back()
            .unwrap()
    }
}

#[test]
fn wheel_diagnostic_reports_containment_and_zero_overflow_on_the_exact_path() {
    let mut scene = Scene::new();
    let root = scene.root;
    let viewport = scene.child(
        root,
        size(80.0, 50.0).with(|style| {
            style.overflow_y = Overflow::Scroll;
            style.overscroll_behavior = OverscrollBehavior::Contain;
        }),
    );
    let row = scene.child(viewport, size(80.0, 80.0));
    scene.layout();
    assert!(scene.tree.set_scroll_offset(viewport, [0.0, 30.0]));
    assert!(scene.wheel(Modifiers::default()));
    let input = scene.latest();
    assert_eq!(input.route.event, RoutingEvent::Wheel);
    assert_eq!(input.route.hit_target, Some(row));
    assert_eq!(input.route.hit_path, [row, viewport, root]);
    assert_eq!(input.route.final_target, Some(viewport));
    assert_eq!(input.route.blocked_by, Some(viewport));
    assert_eq!(input.route.reason, RoutingReason::Contained);
    assert_eq!(input.route.outcome, RoutingOutcome::Blocked);
    assert_eq!(
        input.route.scroll_candidates,
        [ScrollCandidate {
            hit: viewport,
            scroll_target: viewport,
            scroll_limit: [0.0, 30.0],
            overscroll_behavior: OverscrollBehavior::Contain,
            axes: [None, Some(ScrollDecision::Contained)],
        }]
    );
    assert!(input.explanation.contains("containment"));
    scene
        .tree
        .node_mut(row)
        .unwrap()
        .edit_style(|style| style.height = Length::Px(30.0))
        .unwrap();
    scene.layout();
    assert!(!scene.wheel(Modifiers::default()));
    let input = scene.latest();
    assert_eq!(input.route.hit_path, [row, viewport, root]);
    assert_eq!(input.route.blocked_by, None);
    assert_eq!(input.route.outcome, RoutingOutcome::Passed);
    assert_eq!(input.route.reason, RoutingReason::NoHandler);
    assert_eq!(input.route.scroll_candidates[0].scroll_target, viewport);
    assert_eq!(input.route.scroll_candidates[0].scroll_limit, [0.0; 2]);
    assert_eq!(
        input.route.scroll_candidates[0].axes,
        [None, Some(ScrollDecision::Chained)]
    );
    assert!(input.explanation.contains("no overflow"));
}

#[test]
fn overlay_and_ctrl_wheel_report_their_own_routing_decisions() {
    let mut scene = Scene::new();
    let root = scene.root;
    let layer = scene.child(root, size(60.0, 60.0));
    scene
        .tree
        .open_layer(root, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    scene.layout();
    assert!(scene.wheel(Modifiers::default()));
    let input = scene.latest();
    assert_eq!(input.route.hit_path, [layer]);
    assert_eq!(input.route.blocked_by, Some(layer));
    assert_eq!(input.blocker_layer, Some(LayerKind::Popover));
    assert_eq!(input.route.reason, RoutingReason::OverlayBoundary);
    assert!(input.explanation.contains("underlying surface"));

    assert!(scene.tree.close_layer(layer));
    let viewport = scene.child(
        root,
        size(70.0, 60.0).with(|style| style.overflow_y = Overflow::Scroll),
    );
    let row = scene.child(viewport, size(70.0, 100.0));
    scene.layout();
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    assert!(!scene.wheel(ctrl));
    let input = scene.latest();
    assert_eq!(input.route.hit_path, [row, viewport, root]);
    assert_eq!(input.route.reason, RoutingReason::CtrlWheel);
    assert_eq!(input.route.blocked_by, None);
    assert!(input.route.scroll_candidates.is_empty());
    assert!(input.explanation.contains("bypasses default scrolling"));

    scene
        .tree
        .node_mut(viewport)
        .unwrap()
        .edit_style(|style| style.pointer_filter = PointerFilter::StopScroll)
        .unwrap();
    let _ = scene.wheel(ctrl);
    let input = scene.latest();
    assert_eq!(input.route.hit_path, [row, viewport, root]);
    assert_eq!(input.route.reason, RoutingReason::CtrlWheel);
    assert_eq!(input.route.blocked_by, Some(viewport));
    assert_eq!(
        input.blocker_pointer_filter,
        Some(PointerFilter::StopScroll)
    );
    assert_eq!(scene.tree.scroll_offset(viewport), [0.0; 2]);
}

#[test]
fn retired_gesture_owner_remains_the_blocker_through_the_terminal_phase() {
    let mut scene = Scene::new();
    let root = scene.root;
    let layer = scene.child(root, size(60.0, 60.0));
    scene
        .tree
        .open_layer(root, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    scene.layout();
    let event = |phase| {
        PointerPhase::TrackpadScroll([0.0, 8.0], Modifiers::default(), phase)
            .at(PointerId::Mouse, [20.0; 2])
    };
    let _ = scene
        .tree
        .dispatch(root, event(ScrollPhase::Started), Default::default());
    assert!(scene.tree.close_layer(layer));
    assert!(scene.tree.remove_subtree(layer));
    for phase in [ScrollPhase::Moved, ScrollPhase::Ended] {
        assert!(
            scene
                .tree
                .dispatch(root, event(phase), Default::default())
                .consumed
        );
        let input = scene.latest();
        assert_eq!(input.route.event, RoutingEvent::TrackpadScroll(phase));
        assert_eq!(input.route.reason, RoutingReason::SwallowingUntilEnded);
        assert_eq!(input.route.blocked_by, Some(layer));
        assert_eq!(input.blocker_layer, None);
        assert!(input.explanation.contains("until it ends"));
    }
    // Immediate post-Ended ticks stay swallowed during the macOS momentum handoff window.
    scene.tree.tick_caret(0.03);
    assert!(
        scene
            .tree
            .dispatch(root, event(ScrollPhase::Moved), Default::default())
            .consumed
    );
    assert_eq!(
        scene.latest().route.reason,
        RoutingReason::SwallowingUntilEnded
    );
    scene.tree.tick_caret(0.2);
    let _ = scene
        .tree
        .dispatch(root, event(ScrollPhase::Moved), Default::default());
    assert_ne!(
        scene.latest().route.reason,
        RoutingReason::SwallowingUntilEnded
    );
}

#[test]
fn exiting_layer_is_attributed_when_its_latched_gesture_is_blocked() {
    let mut scene = Scene::new();
    let root = scene.root;
    let layer = scene.child(root, size(60.0, 60.0));
    scene
        .tree
        .open_layer(root, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    scene.layout();
    let event = |phase| {
        PointerPhase::TrackpadScroll([0.0, 8.0], Modifiers::default(), phase)
            .at(PointerId::Mouse, [20.0; 2])
    };
    assert!(
        scene
            .tree
            .dispatch(root, event(ScrollPhase::Started), Default::default())
            .consumed
    );
    assert!(!scene.latest().blocker_exiting);
    scene.tree.set_exit_transition(layer, true);
    assert!(scene.tree.retire_layer(layer));
    assert!(
        scene
            .tree
            .pseudo_state(layer)
            .contains(PseudoState::EXITING)
    );
    assert!(
        scene
            .tree
            .dispatch(root, event(ScrollPhase::Moved), Default::default())
            .consumed
    );
    let input = scene.latest();
    assert_eq!(input.route.blocked_by, Some(layer));
    assert!(input.blocker_exiting);
    assert!(input.explanation.contains("scroll owner retired"));
    let trace = scene.model("events").as_object().unwrap()["input_trace"]
        .as_list()
        .unwrap();
    assert_eq!(
        trace.last().unwrap().as_object().unwrap()["blocker_exiting"],
        true.into()
    );
}

#[test]
fn exiting_branch_is_reported_for_skipped_hits_and_descendant_blockers() {
    let mut scene = Scene::new();
    let root = scene.root;
    let underlay = scene.child(root, size(80.0, 40.0));
    let front = scene.child(
        root,
        size(80.0, 40.0).with(|style| style.pointer_filter = PointerFilter::IgnoreTree),
    );
    let nested = scene.child(
        front,
        size(40.0, 30.0).with(|style| style.focus_mode = FocusMode::All),
    );
    for node in [root, underlay, front, nested] {
        scene
            .tree
            .node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
    }
    let probe = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [20.0; 2]);
    let _ = scene.tree.dispatch(root, probe.clone(), Default::default());
    assert!(!scene.latest().blocker_exiting);
    scene.tree.set_exit_transition(front, true);
    assert!(scene.tree.start_branch_exit(front));
    let _ = scene.tree.dispatch(root, probe, Default::default());
    let input = scene.latest();
    assert_eq!(input.route.hit_target, Some(underlay));
    assert_eq!(input.route.blocked_by, None);
    assert_eq!(
        input.route.skipped_hits,
        [SkippedHit {
            node: front,
            reason: RoutingReason::PointerFilter
        }]
    );
    assert!(input.blocker_exiting);
    assert!(input.explanation.contains("skipped"));
    assert!(input.explanation.contains("pointer filter"));

    assert!(!scene.tree.set_focus_in(root, nested));
    let input = scene.latest();
    assert_eq!(input.route.blocked_by, Some(nested));
    assert!(input.blocker_exiting);
    assert!(input.explanation.contains("ineligible"));
}

#[test]
fn entering_exit_does_not_rewrite_a_recorded_hit_or_scroll_decision() {
    let mut scene = Scene::new();
    let root = scene.root;
    let layer = scene.child(root, size(80.0, 40.0));
    let skipped = scene.child(
        layer,
        size(80.0, 40.0).with(|style| style.pointer_filter = PointerFilter::IgnoreTree),
    );
    scene
        .tree
        .open_layer(root, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    scene.layout();

    let probe = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [20.0; 2]);
    let _ = scene.tree.dispatch(root, probe, Default::default());
    let hit = scene.latest();
    assert!(hit.route.skipped_hits.iter().any(|hit| hit.node == skipped));
    assert!(hit.explanation.contains("pointer filter"));
    let (hit_sequence, hit_explanation) = (hit.sequence, hit.explanation);
    assert!(scene.wheel(Modifiers::default()));
    let wheel = scene.latest();
    assert_eq!(wheel.route.reason, RoutingReason::OverlayBoundary);
    assert_eq!(wheel.route.blocked_by, Some(layer));
    let (wheel_sequence, wheel_explanation) = (wheel.sequence, wheel.explanation);

    scene.tree.set_exit_transition(layer, true);
    assert!(scene.tree.retire_layer(layer));
    scene.sync();
    for (sequence, expected) in [
        (hit_sequence, hit_explanation),
        (wheel_sequence, wheel_explanation),
    ] {
        let input = scene
            .tools
            .input_diagnostics(&scene.tree)
            .find(|input| input.sequence == sequence)
            .unwrap();
        assert!(input.blocker_exiting);
        assert_eq!(input.explanation, expected);
    }
}

#[test]
fn why_not_explains_a_locked_edge_without_claiming_overscroll_containment() {
    let mut scene = Scene::new();
    let root = scene.root;
    let viewport = scene.child(
        root,
        size(80.0, 50.0).with(|style| style.overflow_y = Overflow::Scroll),
    );
    scene.child(viewport, size(80.0, 80.0));
    scene.layout();
    scene.tree.set_reduced_motion(true);
    for (phase, delta, point) in [
        (ScrollPhase::Started, 30.0, [20.0, 20.0]),
        (ScrollPhase::Moved, 8.0, [110.0, 20.0]),
    ] {
        let event = PointerPhase::TrackpadScroll([0.0, delta], Modifiers::default(), phase)
            .at(PointerId::Mouse, point);
        assert!(
            scene
                .tree
                .dispatch(root, event, Default::default())
                .consumed
        );
    }
    let input = scene.latest();
    assert_eq!(input.route.hit_target, Some(root));
    assert_eq!(input.route.gesture_owner, Some(viewport));
    assert_eq!(input.route.reason, RoutingReason::LockedScrollBoundary);
    assert!(input.explanation.contains("reached its scroll boundary"));
}

#[test]
fn why_not_separates_skipped_hits_from_modal_and_ime_blockers() {
    let mut scene = Scene::new();
    let root = scene.root;
    let underlay = scene.child(
        root,
        size(80.0, 40.0).with(|style| style.focus_mode = FocusMode::All),
    );
    let front = scene.child(root, size(80.0, 40.0));
    for id in [root, underlay, front] {
        scene
            .tree
            .node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
            .unwrap();
    }
    let probe = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [30.0, 15.0]);
    let _ = scene.tree.dispatch(
        root,
        probe.clone(),
        DispatchOptions {
            hit_filter: Some(&|node, _| node != front),
            ..Default::default()
        },
    );
    let input = scene.latest();
    assert_eq!(input.route.hit_path, [underlay, root]);
    assert_eq!(input.route.blocked_by, None);
    assert_eq!(
        input.route.skipped_hits,
        [SkippedHit {
            node: front,
            reason: RoutingReason::PointerFilter
        }]
    );

    let clip = ClipPath::polygon(&[
        [Length::Px(0.0), Length::Px(0.0)],
        [Length::Px(10.0), Length::Px(0.0)],
        [Length::Px(0.0), Length::Px(10.0)],
    ])
    .unwrap();
    scene
        .tree
        .node_mut(front)
        .unwrap()
        .edit_style(|style| style.clip_path = Some(clip))
        .unwrap();
    let _ = scene.tree.dispatch(root, probe, Default::default());
    let input = scene.latest();
    assert_eq!(input.route.blocked_by, None);
    assert_eq!(
        input.route.skipped_hits,
        [SkippedHit {
            node: front,
            reason: RoutingReason::Clip
        }]
    );
    assert!(
        LayoutBlame::inspect(&scene.tree, front)
            .unwrap()
            .issues
            .contains(&LayoutIssue::ClipPath { by: front })
    );

    let editor = scene
        .tree
        .spawn_child(
            front,
            NodeKind::Text("editor".into()),
            size(40.0, 20.0).with(|style| style.focus_mode = FocusMode::All),
        )
        .unwrap();
    scene.tree.set_text_input(editor, Some(Default::default()));
    scene
        .tree
        .open_layer(root, Layer::new(front, LayerKind::Modal))
        .unwrap();
    assert!(scene.tree.set_focus_in(root, editor));
    assert!(!scene.tree.set_focus_in(root, underlay));
    let input = scene.latest();
    assert!(matches!(input.route.event, RoutingEvent::Focus(_)));
    assert_eq!(input.route.final_target, Some(editor));
    assert_eq!(input.route.blocked_by, Some(front));
    assert_eq!(input.route.reason, RoutingReason::ModalTrap);
    assert_eq!(input.blocker_layer, Some(LayerKind::Modal));

    let _ = scene.tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "編".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let _ = scene.tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Enter,
                modifiers: Modifiers::default(),
                physical_key: None,
            },
            repeat: false,
        },
        Default::default(),
    );
    let input = scene.latest();
    assert_eq!(input.route.event, RoutingEvent::Key);
    assert_eq!(input.route.blocked_by, Some(editor));
    assert_eq!(input.route.reason, RoutingReason::ImePreedit);
    assert!(input.explanation.contains("IME composition"));
}

#[test]
fn layout_blame_reports_contents_wrappers_overflow_clipping_and_flex_shrink() {
    let mut scene = Scene::new();
    let root = scene.root;
    let viewport = scene.child(
        root,
        size(80.0, 50.0).with(|style| style.overflow_y = Overflow::Scroll),
    );
    let wrapper = scene.child(
        viewport,
        NodeStyle::default().with(|style| style.display = Display::Contents),
    );
    let row = scene.child(wrapper, size(70.0, 80.0));
    let flex = scene.child(
        root,
        size(100.0, 30.0).with(|style| style.flex_direction = FlexDirection::Row),
    );
    scene.child(flex, size(100.0, 30.0));
    let shrunk = scene.child(flex, size(40.0, 30.0).with(|style| style.flex_shrink = 1.0));
    scene.layout();

    let blame = LayoutBlame::inspect(&scene.tree, wrapper).unwrap();
    assert_eq!(blame.display, Display::Contents);
    assert_eq!(blame.issues, [LayoutIssue::DisplayContents]);
    let blame = LayoutBlame::inspect(&scene.tree, viewport).unwrap();
    assert_eq!(blame.overflow, [Overflow::Visible, Overflow::Scroll]);
    assert_eq!(blame.scroll_limit, [0.0, 30.0]);
    assert_eq!(
        blame.issues,
        [LayoutIssue::ContentOverflow {
            axes: [false, true]
        }]
    );

    let blame = LayoutBlame::inspect(&scene.tree, row).unwrap();
    assert_eq!(blame.parent, Some(viewport));
    assert_eq!(blame.parent_bounds.unwrap().height, 50.0);
    assert_eq!(blame.bounds.height, 80.0);
    assert_eq!(
        blame.issues,
        [
            LayoutIssue::ParentOverflow {
                parent: viewport,
                axes: [false, true]
            },
            LayoutIssue::Clipped {
                by: viewport,
                axes: [false, true]
            },
        ]
    );

    scene
        .tools
        .select(&mut scene.tree, &mut scene.store, &mut [], Some(shrunk))
        .unwrap();
    let blame = scene.tools.layout_blame(&scene.tree).unwrap();
    assert_eq!(blame.bounds.width, 0.0);
    assert_eq!(blame.flex_shrink, 1.0);
    assert_eq!(
        blame.issues,
        [
            LayoutIssue::ZeroSize {
                axes: [true, false]
            },
            LayoutIssue::FlexShrink {
                parent: flex,
                axis: 0
            },
        ]
    );
    scene.sync();
    let model = scene.model("events").as_object().unwrap();
    let layout = model["layout_blame"].as_object().unwrap();
    assert_eq!(layout["bounds"].as_list().unwrap()[2].as_f64(), Some(0.0));
    let issues = layout["issues"].as_list().unwrap();
    assert_eq!(
        issues[1].as_object().unwrap()["kind"].as_str(),
        Some("FlexShrink")
    );
    assert!(scene.tree.remove_subtree(shrunk));
    assert!(scene.tools.layout_blame(&scene.tree).is_none());
}

#[test]
fn reactive_edges_follow_computed_chains_and_redact_private_paths_in_both_views() {
    let mut scene = Scene::new();
    let source = scene.store.path("host.reactive_count");
    let secret = scene.store.path("host.private_credential_path");
    let [doubled, result, private_mirror, private_result] =
        ["doubled", "result", "private_mirror", "private_result"]
            .map(|name| scene.store.path(name));
    assert!(scene.store.set(source, 7.into()));
    assert!(scene.store.set(secret, "classified-value".into()));
    scene
        .store
        .replace_computed([
            (doubled, Some(CompiledExpr::Direct(source))),
            (result, Some(CompiledExpr::Direct(doubled))),
            (private_mirror, Some(CompiledExpr::Direct(secret))),
            (private_result, Some(CompiledExpr::Direct(private_mirror))),
        ])
        .unwrap();
    let mut mount = scene.mount(
        r#"@fret(1)
        extern sample: Int = "host.reactive_count"
        extern credential: String = "host.private_credential_path"
        export component Main() {
            computed doubled: Int = sample * 2
            computed result: Int = doubled
            computed private_result: String = credential
            col {
                text &readout(f"{result}")
                text &private_readout(private_result)
            }
        }"#,
    );
    let readout = mount.named_node("readout").unwrap();
    let private_readout = mount.named_node("private_readout").unwrap();
    let edges = [
        ReactiveEdge {
            source,
            dependent: doubled,
        },
        ReactiveEdge {
            source: doubled,
            dependent: result,
        },
    ];
    let forward = scene.tools.reactive_edges(&scene.store, source).unwrap();
    assert_eq!(forward.roots, [source]);
    assert!(forward.upstream.is_empty());
    assert_eq!(forward.downstream, edges);
    assert!(!forward.truncated);
    assert_eq!(
        scene
            .tools
            .reactive_edges(&scene.store, result)
            .unwrap()
            .upstream,
        edges
    );
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut mount],
            Some(readout),
        )
        .unwrap();
    let backward = scene
        .tools
        .node_dependencies(&scene.tree, &scene.store, &[&mount])
        .unwrap();
    assert_eq!(backward.node, readout);
    assert_eq!(backward.graph.roots, [source]);
    assert_eq!(backward.graph.downstream, edges);
    assert!(
        backward
            .bindings
            .iter()
            .any(|binding| binding.path == source
                && binding.tree == scene.tree.id()
                && binding.node == readout
                && binding.property == "text")
    );
    assert!(!backward.graph.truncated);
    assert!(scene.store.set(source, 11.into()));
    mount.flush(&mut scene.tree, &mut scene.store).unwrap();
    assert_eq!(scene.tree.text_content(readout).unwrap().as_str(), "22");
    scene
        .tools
        .sync(&mut scene.tree, &mut scene.store, &mut [&mut mount])
        .unwrap();
    let events = scene.model("events").as_object().unwrap();
    let graph = events["node_dependencies"].as_object().unwrap()["graph"]
        .as_object()
        .unwrap();
    assert_eq!(graph["downstream"].as_list().unwrap().len(), 2);

    // Changing privacy invalidates every transitive diagnostic name and value.
    assert!(scene.store.set_privacy(secret, PathPrivacy::Secret));
    mount.flush(&mut scene.tree, &mut scene.store).unwrap();
    let assert_redacted = |graph: &ReactiveEdgeDiagnostic| {
        for path in [secret, private_mirror, private_result] {
            let info = graph.paths.iter().find(|info| info.id == path).unwrap();
            assert!(info.redacted);
            assert!(info.name.is_none());
        }
        assert!(!graph.truncated);
        for private in [
            "private_credential_path",
            "private_mirror",
            "private_result",
            "classified-value",
        ] {
            assert!(!format!("{graph:?}").contains(private));
        }
    };
    for path in [secret, private_mirror, private_result] {
        assert_eq!(
            scene.store.inspect_path(path).unwrap().value,
            InspectedValue::Redacted
        );
        assert_redacted(&scene.tools.reactive_edges(&scene.store, path).unwrap());
    }
    let forward = scene.tools.reactive_edges(&scene.store, secret).unwrap();
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut mount],
            Some(private_readout),
        )
        .unwrap();
    let backward = scene
        .tools
        .node_dependencies(&scene.tree, &scene.store, &[&mount])
        .unwrap();
    assert_redacted(&backward.graph);
    assert_eq!(backward.graph.roots, [secret]);
    assert!(
        backward
            .bindings
            .iter()
            .any(|binding| binding.path == secret
                && binding.node == private_readout
                && binding.property == "text")
    );
    assert!(scene.store.set(secret, "x".into()));
    mount.flush(&mut scene.tree, &mut scene.store).unwrap();
    assert_eq!(
        scene.tools.reactive_edges(&scene.store, secret).unwrap(),
        forward
    );
    assert_eq!(
        scene
            .tools
            .node_dependencies(&scene.tree, &scene.store, &[&mount])
            .unwrap(),
        backward
    );
    scene
        .tools
        .sync(&mut scene.tree, &mut scene.store, &mut [&mut mount])
        .unwrap();
    let assert_private_model = |model: &UiValue| {
        let text = format!("{model:?}");
        for private in [
            "private_credential_path",
            "private_mirror",
            "private_result",
            "classified-value",
        ] {
            assert!(
                !text.contains(private),
                "private diagnostic metadata leaked: {private}"
            );
        }
    };
    assert_private_model(scene.model("events"));
    let events_graph = scene.model("events").as_object().unwrap()["node_dependencies"]
        .as_object()
        .unwrap()["graph"]
        .as_object()
        .unwrap();
    assert_eq!(events_graph["downstream"].as_list().unwrap().len(), 2);
    for path in events_graph["paths"].as_list().unwrap() {
        let path = path.as_object().unwrap();
        assert_eq!(path["name"], UiValue::Null);
        assert_eq!(path["redacted"], true.into());
    }
    scene
        .tools
        .set_view(&mut scene.tree, &mut scene.store, DevToolsView::Store)
        .unwrap();
    for path in [secret, private_mirror, private_result] {
        let action = UiAction::Trigger {
            source: scene.tools.parts().unwrap().panel,
            action: scene
                .store
                .action_interner_mut()
                .intern(actions::SELECT_PATH),
            payload: Some(path.0.into()),
            surface: scene.tree.surface_origin(scene.root),
            source_kind: ChangeSource::Programmatic,
            seat: SeatId::PRIMARY,
            tx: TransactionId::allocate(),
            point: None,
            command_context: None,
        };
        assert_eq!(
            scene
                .tools
                .handle_action(
                    &mut scene.tree,
                    &mut scene.store,
                    &mut [&mut mount],
                    &action
                )
                .unwrap(),
            DevToolsAction::Handled
        );
        scene
            .tools
            .sync(&mut scene.tree, &mut scene.store, &mut [&mut mount])
            .unwrap();
        let model = scene.model("store_model");
        assert_private_model(model);
        let selected = model.as_object().unwrap()["selected"].as_object().unwrap();
        assert_eq!(selected["id"], path.0.into());
        assert_eq!(selected["name"], UiValue::Null);
        assert_eq!(selected["value"], UiValue::Null);
        assert_eq!(selected["revision"], UiValue::Null);
        let graph = model.as_object().unwrap()["reactive_edges"]
            .as_object()
            .unwrap();
        assert_eq!(graph["roots"].as_list().unwrap(), [UiValue::from(path.0)]);
    }
}

#[test]
fn reactive_graph_traversal_is_bounded_and_deduplicates_shared_paths() {
    let mut store = DataStore::new();
    let source = store.path("input");
    let [left, right, tail] = ["left", "right", "tail"].map(|name| store.path(name));
    assert!(store.set(source, 1.into()));
    store
        .replace_computed([
            (left, Some(CompiledExpr::Direct(source))),
            (right, Some(CompiledExpr::Direct(source))),
            (
                tail,
                Some(CompiledExpr::interpolate([
                    CompiledExpr::Direct(left),
                    CompiledExpr::Direct(right),
                ])),
            ),
        ])
        .unwrap();
    let graph = ReactiveEdgeDiagnostic::inspect(&store, source).unwrap();
    assert_eq!(graph.paths.len(), 4);
    assert_eq!(graph.downstream.len(), 4);
    for (source, dependent) in [(source, left), (source, right), (left, tail), (right, tail)] {
        assert!(
            graph
                .downstream
                .contains(&ReactiveEdge { source, dependent })
        );
    }
    assert!(!graph.truncated);
    let aliases: Vec<_> = (0..512)
        .map(|i| store.path(&format!("alias_{i}")))
        .collect();
    store
        .replace_computed(
            aliases
                .iter()
                .map(|&alias| (alias, Some(CompiledExpr::Direct(tail)))),
        )
        .unwrap();
    let graph = ReactiveEdgeDiagnostic::inspect(&store, source).unwrap();
    assert!(graph.truncated);
    assert!(graph.paths.len() < aliases.len());
    for edge in &graph.downstream {
        assert!(graph.paths.iter().any(|path| path.id == edge.source));
        assert!(graph.paths.iter().any(|path| path.id == edge.dependent));
    }
    assert!(ReactiveEdgeDiagnostic::inspect(&store, PathId(u32::MAX)).is_none());
}

#[test]
fn split_pane_container_diagnostics_track_settled_metrics_collapse_and_clip() {
    let mut scene = Scene::new();
    let span = scene.store.path("split_span");
    assert!(scene.store.set(span, UiValue::Length(Length::Px(240.0))));
    let mut mount = scene.mount(
        r#"@fret(1)
        extern span: Length = "split_span"
        export component Main() {
            row &split(w: span, h: 80dp) {
                frame(w: 100dp, h: 80dp)
                col &pane(w: 140dp, h: .fit, overflow: .clip) @container(axis: .inline) {
                    frame &content(w: 80dp, h: 40dp) {
                        when container.w >= 100dp { h: 60dp }
                    }
                }
            }
        }"#,
    );
    let [split, pane, content] =
        ["split", "pane", "content"].map(|handle| mount.named_node(handle).unwrap());
    scene
        .tools
        .select(
            &mut scene.tree,
            &mut scene.store,
            &mut [&mut mount],
            Some(content),
        )
        .unwrap();
    let settle = |scene: &mut Scene, mount: &mut MountedBlueprint| {
        let layout = |scene: &mut Scene| {
            scene
                .tree
                .node_mut(pane)
                .unwrap()
                .edit_style(|style| {
                    style.w = None;
                    style.width = Length::Px(140.0);
                    style.min_width = Length::Px(0.0);
                    style.flex_shrink = 1.0;
                })
                .unwrap();
            scene.layout();
        };
        for _ in 0..3 {
            layout(scene);
            mount.flush(&mut scene.tree, &mut scene.store).unwrap();
        }
        layout(scene);
        scene
            .tools
            .sync(&mut scene.tree, &mut scene.store, &mut [mount])
            .unwrap();
    };
    settle(&mut scene, &mut mount);
    let wide: Vec<_> = scene.tools.container_diagnostics(&scene.tree).collect();
    assert_eq!(wide[0].node, content);
    assert_eq!(wide[1].node, pane);
    assert_eq!(wide[2].node, split);
    assert_eq!(wide[1].layout_metrics[..2], [140.0, 60.0]);
    assert_eq!(wide[0].parent_content_bounds.unwrap().width, 140.0);
    assert!(wide[0].issues.is_empty());
    assert!(wide[1].issues.is_empty());

    assert!(scene.store.set(span, UiValue::Length(Length::Px(100.0))));
    settle(&mut scene, &mut mount);
    let narrow: Vec<_> = scene.tools.container_diagnostics(&scene.tree).collect();
    assert_eq!(narrow[1].layout_metrics[..2], [0.0, 40.0]);
    assert_eq!(narrow[1].clip_axes, [true, true]);
    assert_eq!(narrow[0].parent_content_bounds.unwrap().width, 0.0);
    assert!(narrow[1].issues.contains(&LayoutIssue::ZeroSize {
        axes: [true, false]
    }));
    assert_eq!(narrow[1].flex_shrink, 1.0);
    assert!(narrow[1].issues.contains(&LayoutIssue::FlexShrink {
        parent: split,
        axis: 0
    }));
    assert!(narrow[1].issues.contains(&LayoutIssue::ContentOverflow {
        axes: [true, false]
    }));
    assert!(narrow[0].issues.contains(&LayoutIssue::ParentOverflow {
        parent: pane,
        axes: [true, false]
    }));
    assert!(narrow[0].issues.contains(&LayoutIssue::Clipped {
        by: pane,
        axes: [true, false]
    }));
    let model = scene.model("events").as_object().unwrap();
    let containers = model["container_diagnostics"].as_list().unwrap();
    let pane_model = containers[1].as_object().unwrap();
    assert_eq!(
        pane_model["layout_metrics"].as_list().unwrap()[0].as_f64(),
        Some(0.0)
    );
    assert!(
        pane_model["issues"]
            .as_list()
            .unwrap()
            .iter()
            .any(|issue| issue.as_object().unwrap()["kind"].as_str() == Some("FlexShrink"))
    );
}

#[test]
fn unplaced_layer_keeps_its_containing_box_in_layout_diagnostics() {
    let mut scene = Scene::new();
    let pane = scene.child(
        scene.root,
        size(60.0, 60.0).with(|style| style.overflow_x = Overflow::Clip),
    );
    let layer = scene.child(pane, size(80.0, 40.0));
    scene
        .tree
        .open_layer(scene.root, Layer::new(layer, LayerKind::Popover))
        .unwrap();
    scene.layout();
    assert_eq!(scene.tree.layout_parent(layer), Some(pane));

    let trace: Vec<_> = LayoutBlame::inspect_containers(&scene.tree, layer).collect();
    assert_eq!(
        trace.iter().map(|entry| entry.node).collect::<Vec<_>>(),
        [layer, pane, scene.root]
    );
    assert_eq!(trace[0].parent_content_bounds.unwrap().width, 60.0);
    assert!(trace[0].issues.contains(&LayoutIssue::ParentOverflow {
        parent: pane,
        axes: [true, false]
    }));
    assert!(
        trace[0]
            .issues
            .iter()
            .all(|issue| !matches!(issue, LayoutIssue::Clipped { by, .. } if *by == pane))
    );
}

#[test]
fn wake_diagnostics_report_live_leases_and_drop_retired_occupants() {
    use fret_core::{WakeDemand, WakeReason};

    let mut scene = Scene::new();
    let owner = scene.child(scene.root, size(80.0, 24.0));
    let occupant = scene.tree.occupant_id(owner).unwrap();
    let deadline = 2_000_000_000_u64;

    // Closed DevTools returns None without inspecting the tree.
    assert!(
        fret_devtools::DevTools::default()
            .wake_diagnostics(&scene.tree, 0)
            .is_none()
    );

    let initial = scene.tools.wake_diagnostics(&scene.tree, 0).unwrap();
    assert_eq!(initial.surface, scene.root);
    assert_eq!(initial.demand, WakeDemand::Parked);
    assert!(initial.leases.is_empty());

    let lease = scene.tree.acquire_wake_lease(
        scene.root,
        Some(occupant),
        WakeReason::Toast,
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline,
        },
    );
    scene.sync();
    let scheduled = scene.tools.wake_diagnostics(&scene.tree, 500_000).unwrap();
    assert_eq!(
        scheduled.demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline,
        }
    );
    assert_eq!(scheduled.leases.len(), 1);
    assert_eq!(scheduled.leases[0].id, lease);
    assert_eq!(scheduled.leases[0].lease.reason, WakeReason::Toast);
    assert_eq!(scheduled.leases[0].lease.owner, Some(occupant));

    let events = scene.model("events").as_object().unwrap();
    let wake_model = events["wake"].as_object().unwrap();
    assert_eq!(wake_model["demand"].as_str(), Some("OneShotDeadline"));
    assert_eq!(wake_model["leases"].as_list().unwrap().len(), 1);

    // Retiring the occupant immediately revokes its wake lease and parks the surface.
    let _ = scene.tree.retire_occupant(owner);
    scene.sync();
    let parked = scene.tools.wake_diagnostics(&scene.tree, 500_000).unwrap();
    assert_eq!(parked.demand, WakeDemand::Parked);
    assert!(parked.leases.is_empty());
}

#[test]
fn wake_view_uses_the_injected_clock_and_attributes_builtin_work() {
    use fret_core::{
        WakeDemand, WakeReason,
        behaviors::{Animation, KeyframeTrack, MotionProperty},
    };
    use std::time::Duration;

    let mut scene = Scene::new();
    let owner = scene.child(scene.root, size(80.0, 24.0));
    let occupant = scene.tree.occupant_id(owner).unwrap();
    let now = 5_000_000_000;
    scene.tree.sample_frame_time(now);
    let _timer = scene
        .tree
        .register_scoped_wake(
            scene.root,
            occupant,
            WakeReason::Toast,
            WakeDemand::OneShotDeadline {
                deadline_ns: 3_500_000_000,
            },
            Some(Duration::from_secs(2)),
        )
        .unwrap();
    scene.tree.set_animation(
        owner,
        Some(Animation {
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 1.into()), (1.0, 0.into())],
                )
                .unwrap(),
            ],
            ..Default::default()
        }),
    );
    scene.tree.request_anim_frame(owner);
    scene.sync();

    let events = scene.model("events").as_object().unwrap();
    let wake = events["wake"].as_object().unwrap();
    assert_eq!(wake.get("monotonic_ns"), Some(&(now as f64).into()));
    assert_eq!(wake["demand"].as_str(), Some("ContinuousFrame"));
    let sources = wake["sources"].as_list().unwrap();
    let source = |reason| {
        sources
            .iter()
            .filter_map(UiValue::as_object)
            .find(|source| source["reason"].as_str() == Some(reason))
            .unwrap()
    };
    assert_eq!(
        source("Animation")["demand"].as_str(),
        Some("ContinuousFrame")
    );
    let request = source("ExternalFrameRequest");
    assert_eq!(request["demand"].as_str(), Some("OneShotDeadline"));
    assert_eq!(request["deadline_ns"], (now as f64).into());
    assert_eq!(request["owner"], source("Animation")["owner"]);
    let timer = wake["leases"].as_list().unwrap()[0].as_object().unwrap();
    assert_eq!(timer["deadline_ns"], 6_500_000_000_f64.into());

    assert!(scene.tree.pause_animation(owner, None));
    assert!(scene.tree.admit_anim_frame_requests(scene.root));
    scene.sync();
    let events = scene.model("events").as_object().unwrap();
    let wake = events["wake"].as_object().unwrap();
    assert_eq!(wake["demand"].as_str(), Some("OneShotDeadline"));
    assert_eq!(wake["deadline_ns"], 6_500_000_000_f64.into());
}
