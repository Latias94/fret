use std::time::Duration;

use fret_core::{
    Modifiers, NodeId, PointerButton, PointerId, SeatId, TransactionSink, UiAction,
    input::PointerPhase, layout::ViewportMetrics, paint::PaintOverlay, semantics::SemanticsRole,
    text::TextContent,
};
use fret_data::{
    DataStore, UiValue,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
};
use fret_graph::{
    ConnectionRejectReason, EdgeDraft, GraphConfig, GraphController, GraphInput, GraphMount,
    GraphNode, GraphNodeId, GraphProjection, GraphSnapshot, GraphTransaction, GraphValidator,
};
use fret_render::Rect;
use fret_test::{Finder, FretTester};
use fret_timeline::{
    FrameRate, LoopRegion, RulerLabel, TimelineController, TimelineMode, TimelineMount,
    TimelinePanes, TimelineRenderer, TimelineSelectId, TimelineSnapshot, TimelineTrack, TrackId,
};
use fret_tooling::{
    DocumentIndex, catalog::TagScope, source_diagnostics, standard_descriptor_catalog,
    standard_tags,
};
use fret_ui_assets::BuiltinAssetProvider;

fn mount(source: &str, theme: &str, size: (f32, f32), store: DataStore) -> FretTester {
    let builtin = BuiltinAssetProvider::new();
    let uri = AssetUri::new("studio_canvas_fixture.fret").unwrap();
    let source = format!(
        "@fret(1)\nimport \"@fret-ui/studio/index.fret\"\nimport \"@fret-ui/studio/themes/{theme}.fret\"\n{source}"
    );
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    memory
        .insert(uri.as_str(), AssetBytes::Shared(source.into_bytes().into()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("studio canvas fixture must load synchronously");
    };
    let mut ui =
        FretTester::mount_with_store(blueprint, "Fixture", size, &standard_tags(), store).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn bounds(ui: &FretTester, node: NodeId) -> Rect {
    ui.tree.bounds(node).unwrap()
}

fn assert_text(ui: &FretTester, key: &str, expected: &str) {
    match ui
        .tree
        .kind(node(ui, key))
        .and_then(|kind| kind.text_content())
    {
        Some(TextContent::Plain(text)) => assert_eq!(text, expected, "{key}"),
        actual => panic!("{key}: expected {expected}, got {actual:?}"),
    }
}

struct GraphHost;

impl GraphValidator for GraphHost {
    fn can_connect(
        &self,
        _snapshot: &GraphSnapshot,
        _candidate: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        Ok(())
    }
}

impl TransactionSink<GraphTransaction> for GraphHost {
    type Receipt = ();
    type Rejection = std::convert::Infallible;

    fn apply(&mut self, _batch: GraphTransaction) -> Result<(), Self::Rejection> {
        Ok(())
    }
}

#[test]
fn node_graph_uses_live_graph_mount_projection() {
    let snapshot = GraphSnapshot::new(
        [GraphNode::new(
            GraphNodeId(1),
            "Texture",
            [0.0, 0.0],
            [96.0, 56.0],
        )],
        [],
        [],
    )
    .unwrap();
    let mut graph = GraphController::new(
        snapshot,
        Rect::new(0.0, 0.0, 1.0, 1.0),
        GraphConfig::default(),
    )
    .unwrap();
    let mut store = DataStore::new();
    let path = store.path("graph.view");
    assert!(store.set(path, GraphProjection::read(&graph).to_value()));
    let mut ui = mount(
        r#"
extern readonly graph_view: GraphViewState = "graph.view"
template Fixture {
    NodeGraph(projection: graph_view) { root { height: 180px } }
}"#,
        "dark",
        (480.0, 180.0),
        store,
    );
    let canvas = node(&ui, "graph-canvas");
    let pane = bounds(&ui, canvas);
    assert!(graph.set_viewport(pane));
    assert!(graph.set_view([48.0, 28.0], 1.0));
    let binding = ui
        .with_mount(|tree, store, _, mounted| GraphMount::bind(tree, store, mounted, canvas, path))
        .unwrap()
        .expect("NodeGraph must mount the real graph_canvas tag");
    let publish = |ui: &mut FretTester, graph: &GraphController| {
        assert!(
            ui.with_mount(|tree, store, _, mounted| binding.publish(graph, tree, store, mounted))
                .unwrap()
        );
        ui.pump(Duration::ZERO).unwrap();
    };
    publish(&mut ui, &graph);
    assert_eq!(ui.tree.state_attr(canvas, "data-graph-lod"), Some("full"));
    assert_text(&ui, "graph-zoom", "100%");
    assert_text(&ui, "graph-selection", "0 selected");

    let position = [pane.x + pane.width / 2.0, pane.y + pane.height / 2.0];
    let mut host = GraphHost;
    for input in [
        GraphInput::Press {
            pointer: PointerId::Mouse,
            button: PointerButton::Primary,
            position,
            modifiers: Modifiers::default(),
            space_held: false,
            selection_tool: Default::default(),
        },
        GraphInput::Release {
            pointer: PointerId::Mouse,
            button: PointerButton::Primary,
            position,
        },
    ] {
        graph.handle_input(input, &GraphHost, &mut host).unwrap();
    }
    assert!(graph.set_view([48.0, 28.0], 0.2));
    publish(&mut ui, &graph);
    assert_eq!(
        ui.tree.state_attr(canvas, "data-graph-lod"),
        Some("overview")
    );
    assert_eq!(
        ui.tree.state_attr(canvas, "data-graph-selection"),
        Some("true")
    );
    assert_text(&ui, "graph-zoom", "20%");
    assert_text(&ui, "graph-lod", "Overview");
    assert_text(&ui, "graph-selection", "1 selected");
}

#[test]
fn timeline_mount_drives_both_panes_and_transport() {
    let track = TrackId(1);
    let snapshot = TimelineSnapshot::new(vec![TimelineTrack::group(track, "Camera rig")])
        .unwrap()
        .with_loop_region(LoopRegion {
            start: 0.0,
            end: 4.0,
            enabled: true,
        })
        .unwrap();
    let mut timeline = TimelineController::new(snapshot);
    timeline.set_mode(TimelineMode::Split);
    timeline.set_frame_rate(FrameRate::Fps24);
    let mut store = DataStore::new();
    let binding = TimelineMount::new(&mut store, "timeline", RulerLabel::Timecode);
    binding.publish(&timeline, &mut store, Rect::new(0.0, 0.0, 1.0, 1.0));
    let mut ui = mount(
        r#"
extern readonly rows: List<TimelineTrackRow> = "timeline.rows"
extern readonly ruler: List<TimelineRulerTick> = "timeline.ruler"
extern readonly loop_region: TimelineLoopRegion? = "timeline.loop_region"
extern readonly playhead: Number = "timeline.playhead"
extern readonly selection_count: Number = "timeline.selection_count"
extern readonly mode: RowKey = "timeline.mode"
action change_mode(RowKey) = "timeline.change_mode"
template Fixture {
    TimelineEditor(
        rows: rows, ruler: ruler, loop_region: loop_region, mode: mode,
        playhead: playhead, selection_count: selection_count, fps: 24, snap_enabled: true,
    ) {
        root { height: 266px }
        on mode_change(next) => emit change_mode(next)
    }
}"#,
        "dark",
        (520.0, 266.0),
        store,
    );
    let sheet = node(&ui, "timeline-dope-sheet");
    let curve = node(&ui, "timeline-curve-editor");
    let panes = TimelinePanes::bind(&ui.tree, ui.mounted().unwrap(), Some(sheet), Some(curve));
    let mut renderer = TimelineRenderer::default();
    let pane = bounds(&ui, sheet);
    let curve_bounds = bounds(&ui, curve);
    let overlay = renderer.overlay(&timeline, panes);
    assert_eq!(overlay.bounds(sheet, pane), Some(pane));
    assert_eq!(overlay.bounds(curve, curve_bounds), Some(curve_bounds));
    assert_eq!(pane.x, curve_bounds.x);
    assert_eq!(pane.width, curve_bounds.width);
    assert!(pane.y + pane.height < curve_bounds.y);
    assert_text(&ui, "timeline-playhead", "Frame 0");
    assert_text(&ui, "timeline-selection", "0 selected");
    assert_text(&ui, "timeline-loop", "Loop on");
    assert_text(&ui, "timeline-snap", "Snap on");
    assert_text(&ui, "timeline-fps", "24 fps");

    let scrub = timeline
        .begin_scrub(timeline.time_axis().time_to_screen(1.5))
        .unwrap();
    assert_eq!(
        timeline.begin_loop_drag(fret_timeline::TimeRangePart::End, f64::from(pane.x)),
        Err(fret_timeline::TimelineError::Busy)
    );
    ui.with_mount(|tree, store, base, mounted| {
        binding.flush(&timeline, pane, base, tree, store, mounted)
    })
    .unwrap()
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_text(&ui, "timeline-playhead", "Frame 36");
    assert_text(&ui, "timeline-loop", "Loop on");
    assert!(timeline.cancel(scrub.id).is_some());
    let original_loop = timeline.snapshot().loop_region().unwrap();
    let end = timeline.time_axis().time_to_screen(original_loop.end);
    let drag = timeline
        .begin_loop_drag(fret_timeline::TimeRangePart::End, end)
        .unwrap();
    assert!(timeline.drag_transport(drag.id, end + 50.0).is_some());
    assert_eq!(
        timeline.begin_scrub(end),
        Err(fret_timeline::TimelineError::Busy)
    );
    assert_ne!(
        timeline.loop_region_view(pane).unwrap().region,
        original_loop
    );
    assert!(timeline.cancel(drag.id).is_some());
    assert_eq!(
        timeline.loop_region_view(pane).unwrap().region,
        original_loop
    );
    assert_eq!(timeline.playhead(), 0.0);

    ui.click(
        &Finder::Label("Curve").and(Finder::Role(SemanticsRole::RadioButton)),
        true,
    )
    .unwrap();
    let actions = ui.take_output().actions;
    let [UiAction::Trigger { payload, .. }] = actions.as_slice() else {
        panic!("expected one view mode request, got {actions:?}");
    };
    assert_eq!(
        payload.as_ref().and_then(UiValue::as_str),
        Some("CurveEditor")
    );
    assert!(ui.tree.is_painted(sheet));
    timeline.set_mode(TimelineMode::CurveEditor);
    assert!(timeline.set_playhead(1.75));
    timeline.select(
        SeatId::PRIMARY,
        TimelineSelectId::Track(track),
        Modifiers::default(),
    );
    ui.with_mount(|tree, store, base, mounted| {
        binding.flush(&timeline, pane, base, tree, store, mounted)
    })
    .unwrap()
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_text(&ui, "timeline-playhead", "Frame 42");
    assert_text(&ui, "timeline-selection", "1 selected");
    assert_eq!(node(&ui, "timeline-curve-editor"), curve);
    assert!(!ui.tree.is_painted(sheet));
    assert!(ui.tree.is_painted(curve));
    let overlay = renderer.overlay(&timeline, panes);
    assert_eq!(overlay.bounds(sheet, pane), None);
    assert_eq!(
        overlay.bounds(curve, bounds(&ui, curve)),
        Some(bounds(&ui, curve))
    );
}

fn scrub_frame(ui: &FretTester, label: &str) -> NodeId {
    let matches = Finder::Key("input")
        .and(Finder::Label(label))
        .find(&ui.snapshot());
    let [input] = matches.as_slice() else {
        panic!("expected one input for {label}, got {matches:?}");
    };
    ui.tree.parent(*input).unwrap()
}

#[test]
fn vector_rows_scrub_and_reflow_in_each_palette_and_direction() {
    for theme in ["dark", "slate_dark", "light", "high_contrast"] {
        for direction in ["ltr", "rtl"] {
            let mut store = DataStore::new();
            let offset = store.path("initial_offset");
            let rotation = store.path("initial_rotation");
            assert!(store.set(offset, UiValue::Vec2([1.0, 2.0])));
            assert!(store.set(rotation, UiValue::Vec4([1.0, 2.0, 3.0, 4.0])));
            let source = format!(
                r#"
extern readonly initial_offset: Vec2
extern readonly initial_rotation: Vec4
state offset: Vec2 = initial_offset
state rotation: Vec4 = initial_rotation
template Fixture {{
    col {{
        width: 100vw
        direction: "{direction}"
        gap: 8px
        Vec2Row(value <=> offset, drag_speed: 0.125)
        Vec4Row(value <=> rotation, drag_speed: 0.125)
    }}
}}"#,
            );
            let mut ui = mount(&source, theme, (480.0, 124.0), store);
            let mounted = ui.mounted().unwrap();
            let offset_name = mounted.namespace().qualify("offset");
            let rotation_name = mounted.namespace().qualify("rotation");
            let offset = ui.store.find_path(&offset_name).unwrap();
            let rotation = ui.store.find_path(&rotation_name).unwrap();
            let offsets = ["Offset X", "Offset Y"].map(|label| scrub_frame(&ui, label));
            let axes = ["Rotation X", "Rotation Y", "Rotation Z", "Rotation W"]
                .map(|label| scrub_frame(&ui, label));
            let wide = axes.map(|node| bounds(&ui, node));
            assert!(
                wide.iter()
                    .all(|axis| axis.y == wide[0].y && axis.width > 0.0),
                "{theme}/{direction}: {wide:?}"
            );

            ui.set_viewport(ViewportMetrics::new([280.0, 124.0]));
            ui.pump(Duration::ZERO).unwrap();
            let [x, y, z, w] = axes.map(|node| bounds(&ui, node));
            assert_eq!([x.y, z.y], [y.y, w.y], "{theme}/{direction}");
            assert_eq!([x.x, y.x], [z.x, w.x], "{theme}/{direction}");
            assert!(x.y < z.y, "{theme}/{direction}: expected two rows");
            for [first, second] in [offsets.map(|node| bounds(&ui, node)), [x, y], [z, w]] {
                assert_eq!(first.y, second.y, "{theme}/{direction}");
                assert_eq!(
                    first.x > second.x,
                    direction == "rtl",
                    "{theme}/{direction}"
                );
                for axis in [first, second] {
                    assert_eq!(axis.height, 22.0, "{theme}/{direction}");
                    assert!(
                        axis.x >= 0.0 && axis.x + axis.width <= 280.0 && axis.width > 42.0,
                        "{theme}/{direction}: {axis:?}"
                    );
                }
            }
            for frame in offsets.into_iter().chain(axes) {
                let axis = bounds(&ui, frame);
                let [stripe, ..] = ui.tree.children(frame) else {
                    panic!("expected the axis stripe and scrub parts");
                };
                let stripe = bounds(&ui, *stripe);
                assert_eq!(stripe.width, 2.0, "{theme}/{direction}");
                assert_eq!(
                    stripe.x,
                    if direction == "rtl" {
                        axis.x + axis.width - 2.0
                    } else {
                        axis.x
                    },
                    "{theme}/{direction}"
                );
            }

            for frame in [offsets[0], axes[3]] {
                let handle = ui.tree.find_by_key(frame, "scrub-handle").unwrap();
                let rect = bounds(&ui, handle);
                let start = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
                let end = [start[0] + 8.0, start[1]];
                let pointer = PointerId::Mouse;
                let button = PointerButton::Primary;
                ui.dispatch(PointerPhase::Move([0.0, 0.0]).at(pointer, start));
                ui.dispatch(PointerPhase::Down(button).at(pointer, start));
                ui.dispatch(PointerPhase::Move([8.0, 0.0]).at(pointer, end));
                ui.dispatch(PointerPhase::Up(button).at(pointer, end));
                ui.pump_until_settled().unwrap();
            }
            assert_eq!(
                ui.store.get(offset),
                Some(&UiValue::Vec2([2.0, 2.0])),
                "{theme}/{direction}"
            );
            assert_eq!(
                ui.store.get(rotation),
                Some(&UiValue::Vec4([1.0, 2.0, 3.0, 5.0])),
                "{theme}/{direction}"
            );
            fret_test::check_a11y_invariants(&ui.snapshot()).unwrap();
        }
    }
}

#[test]
fn studio_canvas_sources_have_no_diagnostics() {
    let catalog = standard_descriptor_catalog();
    for (file, source) in [
        (
            "index.fret",
            include_str!("../../../../registries/fret-ui-studio/index.fret"),
        ),
        (
            "node_graph.fret",
            include_str!("../../../../registries/fret-ui-studio/components/node_graph.fret"),
        ),
        (
            "timeline_editor.fret",
            include_str!("../../../../registries/fret-ui-studio/components/timeline_editor.fret"),
        ),
        (
            "vec_rows.fret",
            include_str!("../../../../registries/fret-ui-studio/components/vec_rows.fret"),
        ),
        (
            "canvas_workspace.fret",
            include_str!("../../../../registries/stories/studio/canvas_workspace.fret"),
        ),
    ] {
        let diagnostics = source_diagnostics(
            &DocumentIndex::new(file, source),
            &catalog,
            &TagScope::default(),
        );
        assert!(diagnostics.is_empty(), "{file}: {diagnostics:#?}");
    }
}

#[test]
fn graph_mount_retires_wire_preview_on_escape_and_port_removal() {
    use fret_core::{EditPhase, KeyCode};
    use fret_graph::{GraphEdit, PortDirection, PortId, PortSide, PortSlot, PortSpec};

    #[derive(Default)]
    struct Journal(Vec<GraphTransaction>);

    impl TransactionSink<GraphTransaction> for Journal {
        type Receipt = ();
        type Rejection = std::convert::Infallible;

        fn apply(&mut self, transaction: GraphTransaction) -> Result<(), Self::Rejection> {
            self.0.push(transaction);
            Ok(())
        }
    }

    let mut texture = GraphNode::new(GraphNodeId(1), "Texture", [0.0, 0.0], [96.0, 56.0]);
    texture.ports.push(PortSpec {
        key: PortId(1),
        label: "Color".into(),
        direction: PortDirection::Output,
        type_tag: "color".into(),
        slot: PortSlot::Anchored {
            side: PortSide::Right,
            fraction: 0.5,
        },
    });
    let mut material = GraphNode::new(GraphNodeId(2), "Material", [190.0, 0.0], [96.0, 56.0]);
    material.ports.push(PortSpec {
        key: PortId(1),
        label: "Base color".into(),
        direction: PortDirection::Input,
        type_tag: "color".into(),
        slot: PortSlot::Anchored {
            side: PortSide::Left,
            fraction: 0.5,
        },
    });
    let snapshot = GraphSnapshot::new([texture, material.clone()], [], []).unwrap();
    let mut graph = GraphController::new(
        snapshot,
        Rect::new(0.0, 0.0, 1.0, 1.0),
        GraphConfig::default(),
    )
    .unwrap();
    let mut store = DataStore::new();
    let path = store.path("graph.view");
    assert!(store.set(path, GraphProjection::read(&graph).to_value()));
    let mut ui = mount(
        r#"
extern readonly graph_view: GraphViewState = "graph.view"
template Fixture {
    NodeGraph(projection: graph_view) { root { height: 220px } }
}
"#,
        "dark",
        (520.0, 220.0),
        store,
    );
    let canvas = node(&ui, "graph-canvas");
    assert!(graph.set_viewport(bounds(&ui, canvas)));
    assert!(graph.set_view([143.0, 28.0], 1.0));
    assert!(ui.tree.set_focus_in(ui.root(), canvas));
    let binding = ui
        .with_mount(|tree, store, _, mounted| GraphMount::bind(tree, store, mounted, canvas, path))
        .unwrap()
        .unwrap();
    let publish = |ui: &mut FretTester, graph: &GraphController| {
        assert!(
            ui.with_mount(|tree, store, _, mounted| binding.publish(graph, tree, store, mounted))
                .unwrap()
        );
        ui.pump(Duration::ZERO).unwrap();
    };
    let start = graph.view().data_to_screen([96.0, 28.0]).map(|v| v as f32);
    let end = graph.view().data_to_screen([190.0, 28.0]).map(|v| v as f32);
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    #[cfg(not(target_arch = "wasm32"))]
    let native = |ui: &FretTester| {
        use fret_a11y::{Accessibility, GraftTarget, accesskit};
        use fret_core::text::TextLayoutCache;

        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let update = bridge
            .update(
                &ui.tree,
                ui.root(),
                &mut TextLayoutCache::new(),
                GraftTarget {
                    tree_id: accesskit::TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .pop()
            .unwrap();
        assert_eq!(Some(update.focus), bridge.published_id(canvas));
        update
    };
    let mut journal = Journal::default();
    for remove_port in [false, true] {
        journal.0.clear();
        for input in [
            GraphInput::Press {
                pointer,
                button,
                position: start,
                modifiers: Modifiers::default(),
                space_held: false,
                selection_tool: Default::default(),
            },
            GraphInput::Move {
                pointer,
                position: end,
            },
        ] {
            assert!(graph.handle_input(input, &GraphHost, &mut journal).unwrap());
        }
        publish(&mut ui, &graph);
        assert_eq!(
            ui.tree.state_attr(canvas, "data-graph-connection"),
            Some("valid")
        );
        let status = Finder::Role(SemanticsRole::Status).find(&ui.snapshot());
        assert_eq!(status.len(), 1);
        assert!(
            matches!(ui.tree.kind(status[0]).and_then(|node| node.text_content()), Some(TextContent::Plain(text)) if text == "Valid connection")
        );
        assert_eq!(ui.tree.focused(), Some(canvas));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let update = native(&ui);
            let statuses: Vec<_> = update
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == fret_a11y::accesskit::Role::Status)
                .collect();
            assert!(
                statuses
                    .iter()
                    .any(|(_, node)| { node.value().or(node.label()) == Some("Valid connection") }),
                "{statuses:?}"
            );
        }

        if remove_port {
            let replacement = GraphSnapshot::new([material.clone()], [], []).unwrap();
            graph.replace_snapshot(replacement, &mut journal).unwrap();
        } else {
            assert!(
                graph
                    .handle_input(
                        GraphInput::Key {
                            key: KeyCode::Escape,
                            modifiers: Modifiers::default(),
                            pressed: true
                        },
                        &GraphHost,
                        &mut journal
                    )
                    .unwrap()
            );
        }
        publish(&mut ui, &graph);
        assert!(graph.connection_preview().is_none());
        assert!(
            ui.tree
                .state_attr(canvas, "data-graph-connection")
                .is_none()
        );
        assert!(
            Finder::Role(SemanticsRole::Status)
                .find(&ui.snapshot())
                .is_empty()
        );
        #[cfg(not(target_arch = "wasm32"))]
        assert!(
            !native(&ui)
                .nodes
                .iter()
                .any(|(_, node)| { node.role() == fret_a11y::accesskit::Role::Status })
        );
        graph
            .handle_input(
                GraphInput::Release {
                    pointer,
                    button,
                    position: end,
                },
                &GraphHost,
                &mut journal,
            )
            .unwrap();
        assert!(matches!(
            journal.0.first(),
            Some(GraphTransaction {
                phase: EditPhase::Begin,
                edit: GraphEdit::Connect { .. },
                ..
            })
        ));
        assert_eq!(
            journal
                .0
                .iter()
                .filter(|sample| sample.phase == EditPhase::Cancel)
                .count(),
            1
        );
        assert!(
            journal
                .0
                .iter()
                .all(|sample| sample.phase != EditPhase::Commit)
        );
    }
}
