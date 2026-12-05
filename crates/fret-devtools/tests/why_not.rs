use fret_core::{
    ClipPath, DispatchOptions, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId,
    NodeKind, NodeStyle, PointerFilter, PointerId, RoutingEvent, RoutingOutcome, RoutingReason,
    ScrollCandidate, ScrollDecision, ScrollPhase, SkippedHit, UiTree,
    behaviors::{Layer, LayerKind},
    input::PointerPhase,
    layout::{
        Display, FlexDirection, LayoutPass, Length, Overflow, OverscrollBehavior, ViewportMetrics,
    },
};
use fret_data::{DataStore, UiValue, parse_blueprint};
use fret_devtools::{
    DevTools, DevToolsParts, DevToolsSkin, DevToolsView, InputDiagnostic, LayoutBlame, LayoutIssue,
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
    let model = scene
        .store
        .inspect_paths(usize::MAX)
        .find_map(|(path, name, _)| name.ends_with(".events").then_some(path))
        .and_then(|path| scene.store.public_value(path))
        .and_then(UiValue::as_object)
        .unwrap();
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
