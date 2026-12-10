#[cfg(all(target_os = "macos", feature = "gpu-tests"))]
#[path = "shader_graph/metal.rs"]
mod metal;
mod support;

use std::collections::BTreeSet;

use fret_base::{BaseRuntime, CONTROL_TAGS};
use fret_canvas::{CURVE_SDF_SHADER_WGSL, SdfCurveInstance, hit_test_cubic, sample_cubic_at_t};
use fret_core::{
    Direction, EditPhase, NodeKind, NodeStyle, TransactionSink, UiTree, text::TextStyle,
};
use fret_data::{DataStore, UiBlueprint, UiValue, parse_blueprint, patch::MountOptions};
use fret_graph::{
    ConnectionRejectReason, ConnectionTarget, EdgeDraft, EdgeId, GRAPH_CANVAS_TAG, GraphConfig,
    GraphController, GraphEdge, GraphEdit, GraphHit, GraphInput, GraphLabelKind, GraphLodConfig,
    GraphLodTier, GraphMinimap, GraphMount, GraphNode, GraphNodeId, GraphPaint, GraphRenderOutput,
    GraphSnapshot, GraphTransaction, GraphValidator, GraphWirePaint, PortDirection, PortId,
    PortRef, PortSide, PortSlot, PortSpec, STROKE_SHADER_WGSL, SelectionTool, build_graph_sandwich,
    build_graph_scene,
    geometry::{node_rect, port_anchor, screen_to_world},
};
use fret_render::{BorderWidths, Color, DrawCmd, DrawList, MaterialId, QuadPaint, Rect};
use fret_test::{FretTester, measure_allocations};
use support::{MOUSE, movement, press, release, screen, send};

const FLOAT_IN: PortId = PortId(1);
const FLOAT_OUT: PortId = PortId(2);
const VEC3_IN: PortId = PortId(3);
const VEC3_OUT: PortId = PortId(4);
const TEX_IN: PortId = PortId(5);
const TEX_OUT: PortId = PortId(6);
const A: GraphNodeId = GraphNodeId(0);
const B: GraphNodeId = GraphNodeId(1);
const C: GraphNodeId = GraphNodeId(2);
const WIRES: usize = 1_000;
const WIRE_MATERIAL: MaterialId = MaterialId(4);

#[derive(Debug)]
struct ShaderRules;

impl GraphValidator for ShaderRules {
    fn can_connect(
        &self,
        graph: &GraphSnapshot,
        draft: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        let from = graph
            .port(draft.from)
            .ok_or(ConnectionRejectReason::Direction)?;
        let to = graph
            .port(draft.to)
            .ok_or(ConnectionRejectReason::Direction)?;
        if (from.direction, to.direction) != (PortDirection::Output, PortDirection::Input) {
            return Err(ConnectionRejectReason::Direction);
        }
        if from.type_tag != to.type_tag {
            return Err(ConnectionRejectReason::TypeMismatch);
        }
        if draft.from.node == draft.to.node {
            return Err(ConnectionRejectReason::SelfLoop);
        }
        if graph.edges().any(|edge| {
            Some(edge.id) != draft.replacing && edge.from() == draft.from && edge.to() == draft.to
        }) {
            return Err(ConnectionRejectReason::Duplicate);
        }
        let mut visited = BTreeSet::new();
        let mut pending = vec![draft.to.node];
        while let Some(node) = pending.pop() {
            if node == draft.from.node {
                return Err(ConnectionRejectReason::Cycle);
            }
            if visited.insert(node) {
                pending.extend(
                    graph
                        .edges()
                        .filter(|edge| edge.from_node == node && Some(edge.id) != draft.replacing)
                        .map(|edge| edge.to_node),
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct ShaderHost {
    document: GraphSnapshot,
    phases: Vec<EditPhase>,
    undo: Vec<GraphTransaction>,
}

impl TransactionSink<GraphTransaction> for ShaderHost {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(&mut self, tx: GraphTransaction) -> Result<(), Self::Rejection> {
        self.phases.push(tx.phase);
        if tx.phase == EditPhase::Commit {
            let GraphEdit::Connect {
                original,
                candidate: Some(draft),
                ..
            } = &tx.edit
            else {
                return Err("expected connection");
            };
            ShaderRules
                .can_connect(&self.document, *draft)
                .map_err(|_| "shader edge rejected")?;
            let edge = if let Some(original) = original {
                if self.document.edge(original.id) != Some(original) {
                    return Err("stale shader edge");
                }
                GraphEdge {
                    from_node: draft.from.node,
                    from_port: draft.from.port,
                    to_node: draft.to.node,
                    to_port: draft.to.port,
                    ..original.clone()
                }
            } else {
                GraphEdge::new(
                    EdgeId(10_000 + self.undo.len() as u64),
                    draft.from,
                    draft.to,
                )
            };
            self.document
                .put_edge(edge)
                .map_err(|_| "invalid shader graph")?;
            self.undo.push(tx);
        }
        Ok(())
    }
}

fn shader_node(index: usize) -> GraphNode {
    let x = 20.0 + (index % 25) as f32 * 160.0;
    let y = 20.0 + (index / 25) as f32 * 115.0;
    let title = match index {
        0 => "UV Scale".into(),
        1 => "Texture Sample".into(),
        2 => "Surface".into(),
        _ => format!("Mix {index}"),
    };
    let mut node = GraphNode::new(GraphNodeId(index as u64), title, [x, y], [112.0, 92.0]);
    for (input, output, tag, fraction) in [
        (FLOAT_IN, FLOAT_OUT, "Float", 0.43),
        (VEC3_IN, VEC3_OUT, "Vec3", 0.66),
        (TEX_IN, TEX_OUT, "Texture2D", 0.89),
    ] {
        node.ports.extend([
            PortSpec {
                key: input,
                direction: PortDirection::Input,
                label: tag.into(),
                type_tag: tag.into(),
                slot: PortSlot::Anchored {
                    side: PortSide::Left,
                    fraction,
                },
            },
            PortSpec {
                key: output,
                direction: PortDirection::Output,
                label: tag.into(),
                type_tag: tag.into(),
                slot: PortSlot::Local {
                    offset: [112.0, 92.0 * fraction],
                    normal: [1.0, 0.0],
                },
            },
        ]);
    }
    node
}

fn make_shader_graph(count: usize, viewport: Rect) -> GraphController {
    let edges = (1..count).filter(|index| index % 25 != 0).map(|index| {
        GraphEdge::new(
            EdgeId(index as u64),
            PortRef::new(GraphNodeId(index as u64 - 1), FLOAT_OUT),
            PortRef::new(GraphNodeId(index as u64), FLOAT_IN),
        )
    });
    let snapshot = GraphSnapshot::new((0..count).map(shader_node), edges, []).unwrap();
    GraphController::new(snapshot, viewport, GraphConfig::default()).unwrap()
}

fn port(graph: &GraphController, node: GraphNodeId, key: PortId) -> [f32; 2] {
    let point = port_anchor(
        graph.snapshot().node(node).unwrap(),
        graph.snapshot().port(PortRef::new(node, key)).unwrap(),
    )
    .point;
    screen(graph, point)
}

#[test]
fn shader_validator_rejects_types_and_cycles_and_accepts_magnetic_snap() {
    let mut graph = make_shader_graph(3, Rect::new(0.0, 0.0, 580.0, 180.0));
    graph.set_view([290.0, 90.0], 1.0);
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };
    let start = port(&graph, C, FLOAT_OUT);
    let target = port(&graph, A, FLOAT_IN);
    send(&mut graph, press(start), &ShaderRules, &mut host);
    send(&mut graph, movement(target), &ShaderRules, &mut host);
    assert!(matches!(
        &graph.connection_preview().unwrap().target,
        Some(ConnectionTarget::Rejected {
            reason: ConnectionRejectReason::Cycle,
            ..
        })
    ));
    send(&mut graph, release(target), &ShaderRules, &mut host);
    assert_eq!(host.phases, [EditPhase::Begin, EditPhase::Cancel]);
    assert!(host.undo.is_empty());

    let start = port(&graph, A, TEX_OUT);
    let bad = port(&graph, B, VEC3_IN);
    send(&mut graph, press(start), &ShaderRules, &mut host);
    send(&mut graph, movement(bad), &ShaderRules, &mut host);
    assert!(matches!(
        &graph.connection_preview().unwrap().target,
        Some(ConnectionTarget::Rejected {
            reason: ConnectionRejectReason::TypeMismatch,
            ..
        })
    ));
    send(&mut graph, release(bad), &ShaderRules, &mut host);
    assert_eq!(host.phases.last(), Some(&EditPhase::Cancel));
    assert!(host.undo.is_empty());
    assert_eq!(host.document, *graph.snapshot());

    send(&mut graph, press(start), &ShaderRules, &mut host);
    let anchor = port(&graph, B, TEX_IN);
    let near = [anchor[0] - 10.0, anchor[1]];
    send(&mut graph, movement(near), &ShaderRules, &mut host);
    assert_eq!(graph.connection_preview().unwrap().cubic[3], anchor);
    assert!(matches!(
        &graph.connection_preview().unwrap().target,
        Some(ConnectionTarget::Valid { .. })
    ));
    let mut output = GraphRenderOutput::default();
    build_graph_scene(&graph, &GraphPaint::default(), WIRE_MATERIAL, &mut output);
    assert_eq!(output.wire_batches().len(), 2);
    send(&mut graph, release(near), &ShaderRules, &mut host);
    assert_eq!(host.undo.len(), 1);
    assert_eq!(
        &host.phases[4..],
        [EditPhase::Begin, EditPhase::Live, EditPhase::Commit]
    );
    assert!(host.document.edge(EdgeId(10_000)).is_some());
    graph
        .replace_snapshot(host.document.clone(), &mut host)
        .unwrap();
    assert_eq!(
        graph.geometry().wire(EdgeId(10_000)).unwrap().cubic[3],
        anchor
    );
}

#[test]
fn snap_requires_a_visible_port_marker() {
    let pane = Rect::new(10.0, 20.0, 150.0, 140.0);
    let mut target = shader_node(1);
    target.position = [170.0, 20.0];
    let snapshot = GraphSnapshot::new([shader_node(0), target], [], []).unwrap();
    let mut graph = GraphController::new(snapshot.clone(), pane, GraphConfig::default()).unwrap();
    let mut host = ShaderHost {
        document: snapshot,
        phases: Vec::new(),
        undo: Vec::new(),
    };
    let target = PortRef::new(B, FLOAT_IN);
    let paint = GraphPaint::default();
    let mut output = GraphRenderOutput::default();
    for (center, expected) in [(85.0, None), (93.0, Some(target))] {
        assert!(graph.set_view([center, 90.0], 1.0));
        let start = port(&graph, A, FLOAT_OUT);
        let end = [158.0, start[1]];
        let marker = port(&graph, B, FLOAT_IN);
        build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
        assert_eq!(
            output.draw_list().commands().iter().any(|command| {
                matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
                    if *fill == paint.port && bounds.contains(marker[0], marker[1]))
            }),
            expected.is_some()
        );
        assert_eq!(
            graph.hit_test(end),
            expected.map_or(GraphHit::Canvas, GraphHit::Port)
        );
        send(&mut graph, press(start), &ShaderRules, &mut host);
        send(&mut graph, movement(end), &ShaderRules, &mut host);
        assert_eq!(
            graph
                .connection_preview()
                .unwrap()
                .target
                .as_ref()
                .map(ConnectionTarget::port),
            expected
        );
        send(&mut graph, release(end), &ShaderRules, &mut host);
        let phase = if expected.is_some() {
            EditPhase::Commit
        } else {
            EditPhase::Cancel
        };
        assert_eq!(host.phases.last(), Some(&phase));
    }
}

#[test]
fn compact_threshold_hides_pointer_ports_but_keeps_the_keyboard_marker() {
    let mut graph = make_shader_graph(1, Rect::new(0.0, 0.0, 160.0, 100.0));
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };
    let paint = GraphPaint::default();
    let mut output = GraphRenderOutput::default();
    let reference = PortRef::new(A, FLOAT_IN);
    let marker_count = |output: &GraphRenderOutput, color| {
        output
            .draw_list()
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == color))
            .count()
    };

    assert!(graph.set_view([76.0, 66.0], 0.36));
    assert_eq!(graph.lod(), GraphLodTier::Compact);
    assert!(graph.detail_opacity() > 0.0);
    assert_eq!(
        graph.hit_test(port(&graph, A, FLOAT_IN)),
        GraphHit::Port(reference)
    );
    build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
    assert_eq!(
        marker_count(
            &output,
            Color {
                a: paint.port.a * graph.detail_opacity(),
                ..paint.port
            }
        ),
        6
    );

    assert!(graph.set_view([76.0, 66.0], 0.35));
    assert_eq!(graph.lod(), GraphLodTier::Compact);
    assert_eq!(graph.detail_opacity(), 0.0);
    let point = port(&graph, A, FLOAT_IN);
    assert_eq!(graph.visible_ports().count(), 0);
    assert_eq!(graph.hit_test(point), GraphHit::NodeBody(A));
    send(&mut graph, movement(point), &ShaderRules, &mut host);
    assert_eq!(graph.hover(), GraphHit::NodeBody(A));
    build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
    assert_eq!(marker_count(&output, paint.selection), 0);

    for key in [
        fret_core::KeyCode::Tab,
        fret_core::KeyCode::Character("]".into()),
    ] {
        send(
            &mut graph,
            GraphInput::Key {
                key,
                modifiers: Default::default(),
                pressed: true,
            },
            &ShaderRules,
            &mut host,
        );
    }
    assert_eq!(graph.focused_port(), Some(reference));
    assert_eq!(graph.hit_test(point), GraphHit::NodeBody(A));
    build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
    assert_eq!(marker_count(&output, paint.selection), 1);
    assert!(output.draw_list().commands().iter().any(|command| {
        matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
            if *fill == paint.selection && bounds.contains(point[0], point[1]))
    }));
}

#[test]
fn compact_connection_feedback_paints_over_neighboring_markers() {
    let mut target = shader_node(1);
    target.ports.extend((0..12).map(|index| PortSpec {
        key: PortId(10 + index),
        direction: PortDirection::Input,
        label: "Float".into(),
        type_tag: "Float".into(),
        slot: PortSlot::Local {
            offset: [0.0, 42.0 + index as f32 * 2.0],
            normal: [-1.0, 0.0],
        },
    }));
    let snapshot = GraphSnapshot::new([shader_node(0), target], [], []).unwrap();
    let mut graph = GraphController::new(
        snapshot.clone(),
        Rect::new(0.0, 0.0, 150.0, 100.0),
        GraphConfig::default(),
    )
    .unwrap();
    let mut host = ShaderHost {
        document: snapshot,
        phases: Vec::new(),
        undo: Vec::new(),
    };
    assert!(graph.set_view([160.0, 70.0], 0.4));
    assert_eq!(graph.lod(), GraphLodTier::Compact);
    let paint = GraphPaint::default();
    let mut output = GraphRenderOutput::default();
    let end = port(&graph, B, FLOAT_IN);
    for (source, feedback) in [
        (FLOAT_OUT, paint.connection_ok),
        (VEC3_OUT, paint.connection_rejected),
    ] {
        let start = port(&graph, A, source);
        send(&mut graph, press(start), &ShaderRules, &mut host);
        if source == VEC3_OUT {
            let (_, allocations) = measure_allocations(|| {
                send(&mut graph, movement(end), &ShaderRules, &mut host);
            });
            assert_eq!(allocations, 0);
        } else {
            send(&mut graph, movement(end), &ShaderRules, &mut host);
        }
        build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
        let [.., DrawCmd::SdfQuad { bounds, fill, .. }, DrawCmd::PopClip] =
            output.draw_list().commands()
        else {
            panic!("expected a port marker before the pane clip ends");
        };
        assert_eq!(*fill, feedback);
        assert!(bounds.contains(end[0], end[1]));
        send(
            &mut graph,
            GraphInput::Key {
                key: fret_core::KeyCode::Escape,
                modifiers: fret_core::Modifiers::default(),
                pressed: true,
            },
            &ShaderRules,
            &mut host,
        );
    }
}

#[test]
fn warmed_graph_extraction_reuses_grid_wire_and_lasso_storage() {
    let mut graph = make_shader_graph(50, Rect::new(0.0, 0.0, 600.0, 200.0));
    assert!(graph.set_view([300.0, 100.0], 1.0));
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };
    send(
        &mut graph,
        GraphInput::Press {
            pointer: MOUSE,
            button: fret_core::PointerButton::Primary,
            position: [5.0, 5.0],
            modifiers: Default::default(),
            space_held: false,
            selection_tool: SelectionTool::Lasso,
        },
        &ShaderRules,
        &mut host,
    );
    for index in 1..32 {
        let point = [5.0 + index as f32 * 4.0, 5.0 + (index % 2) as f32 * 12.0];
        send(&mut graph, movement(point), &ShaderRules, &mut host);
    }
    let paint = GraphPaint::default();
    let mut output = GraphRenderOutput::default();
    build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
    assert!(!output.wire_mesh().vertices.is_empty());
    let quads = |out: &GraphRenderOutput| {
        out.draw_list()
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCmd::SdfQuad { .. }))
            .count()
    };
    let with_lasso = quads(&output);
    let (_, allocations) = measure_allocations(|| {
        for _ in 0..120 {
            build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
            assert_eq!(quads(&output), with_lasso);
        }
    });
    assert_eq!(allocations, 0);
    send(
        &mut graph,
        GraphInput::Key {
            key: fret_core::KeyCode::Escape,
            modifiers: fret_core::Modifiers::default(),
            pressed: true,
        },
        &ShaderRules,
        &mut host,
    );
    build_graph_scene(&graph, &paint, WIRE_MATERIAL, &mut output);
    assert_eq!(with_lasso - quads(&output), 32);
}

#[test]
fn shader_overview_keeps_500_keyed_cards_wires_and_headers() {
    let pane = Rect::new(40.0, 28.0, 1000.0, 640.0);
    let mut graph = make_shader_graph(500, pane);
    let mut output = GraphRenderOutput::default();
    let settings = GraphPaint::default();
    assert_eq!(
        GraphLodConfig::new(0.7, 0.3).unwrap().tier(0.6),
        GraphLodTier::Compact
    );
    assert!(GraphLodConfig::new(0.3, 0.7).is_none());
    let wire = *graph.geometry().wire(EdgeId(1)).unwrap();

    for (zoom, tier) in [
        (1.0, GraphLodTier::Full),
        (0.55, GraphLodTier::Full),
        (0.5, GraphLodTier::Compact),
        (0.35, GraphLodTier::Compact),
        (0.349, GraphLodTier::Overview),
        (0.1875, GraphLodTier::Overview),
    ] {
        let center = if zoom == 0.1875 {
            [1986.0, 1148.0]
        } else {
            [390.0, 210.0]
        };
        assert!(graph.set_view(center, zoom));
        build_graph_scene(&graph, &settings, WIRE_MATERIAL, &mut output);
        assert_eq!(graph.lod(), tier);
        assert_eq!(*graph.geometry().wire(EdgeId(1)).unwrap(), wire);
        let a = graph.snapshot().node(A).unwrap();
        let rect = node_rect(a);
        let header = [rect.x + 24.0, rect.y + 12.0];
        assert_round_trip(&graph, header);
        assert_eq!(
            graph.hit_test(screen(&graph, header)),
            GraphHit::NodeHeader(A)
        );
        let middle = sample_cubic_at_t(wire.cubic, 0.5).point;
        let point = screen(&graph, middle);
        assert_round_trip(&graph, middle);
        assert_eq!(graph.hit_test(point), GraphHit::Edge(EdgeId(1)));
        let expected_port = if zoom > 0.35 {
            GraphHit::Port(PortRef::new(A, FLOAT_OUT))
        } else {
            GraphHit::NodeBody(A)
        };
        assert_eq!(graph.hit_test(port(&graph, A, FLOAT_OUT)), expected_port);
        assert_eq!(
            output
                .labels()
                .iter()
                .any(|label| matches!(label.kind, GraphLabelKind::Port(_))),
            tier == GraphLodTier::Full
        );
    }
    assert!(output.labels().is_empty());
    assert_eq!(
        output
            .draw_list()
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCmd::SdfQuad { .. }))
            .count(),
        1000 + graph.view().grid().ticks.len() + 1
    );
    let mut tree = UiTree::new();
    let key = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut tester = FretTester::new(tree, DataStore::new(), key, (1080.0, 700.0));
    assert!(
        tester
            .text_cache()
            .register_font_bytes(ttf_noto_sans::REGULAR)
            > 0
    );
    assert!(graph.set_view([390.0, 210.0], 0.55));
    build_graph_scene(&graph, &settings, WIRE_MATERIAL, &mut output);
    let first = output.labels().first().unwrap();
    assert_eq!(first.text, "UV Scale");
    let mut labels = DrawList::new();
    let tree_id = tester.tree.id();
    first.paint(
        &mut labels,
        tester.text_cache(),
        (tree_id, key),
        TextStyle::default().resolve(Direction::Ltr, None, 13.0),
        1.0,
        Color::WHITE,
    );
    assert!(
        labels
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::GlyphRun { .. }))
    );
}

fn assert_round_trip(graph: &GraphController, world: [f32; 2]) {
    let view = graph.view();
    let exact = view.data_to_screen(world.map(f64::from));
    let projected = screen(graph, world);
    assert_eq!(projected, exact.map(|axis| axis as f32));
    assert!(
        view.screen_to_data(exact)
            .into_iter()
            .zip(world)
            .all(|(actual, expected)| (actual - f64::from(expected)).abs() < 1e-9)
    );
    let restored = screen_to_world(view, projected);
    assert!(
        restored
            .into_iter()
            .zip(world)
            .all(|(actual, expected)| (actual - expected).abs() < 0.0002)
    );
}

#[test]
fn minimap_recenter_uses_the_same_camera() {
    let pane = Rect::new(40.0, 30.0, 600.0, 300.0);
    let mut graph = make_shader_graph(500, pane);
    let mini = GraphMinimap::new(&graph, Rect::new(12.0, 17.0, 240.0, 180.0)).unwrap();
    let world = [1000.0, 560.0];
    let destination = mini.project_point(world).unwrap();
    assert!(mini.recenter(&mut graph, destination));
    assert!(
        graph
            .view()
            .center()
            .into_iter()
            .zip(world)
            .all(|(actual, expected)| (actual - f64::from(expected)).abs() < 0.001)
    );
    let [x, y] = screen(&graph, world);
    assert!((x - 340.0).abs() < 0.0001 && (y - 180.0).abs() < 0.0001);
    let tracked = GraphMinimap::new(&graph, mini.frame).unwrap();
    assert!(
        tracked
            .viewport_rect
            .contains(destination[0], destination[1])
    );
    assert!(mini.recenter(&mut graph, [mini.frame.x - 30.0, destination[1]]));
    assert!((graph.view().center()[0] - f64::from(mini.world_bounds.x)).abs() < 0.001);
}

pub(crate) fn stress_graph() -> GraphController {
    let nodes = [
        GraphNode::new(A, "Source", [24.0, 20.0], [65.0, 390.0]),
        GraphNode::new(B, "Surface", [420.0, 28.0], [65.0, 390.0]),
    ];
    let [mut source, mut target] = nodes;
    source.ports.extend((0..40).map(|row| PortSpec {
        key: PortId(row),
        label: "Float".into(),
        direction: PortDirection::Output,
        type_tag: "Float".into(),
        slot: PortSlot::Local {
            offset: [65.0, 34.0 + row as f32 * 8.0],
            normal: [1.0, 0.0],
        },
    }));
    target.ports.extend((0..40).map(|row| PortSpec {
        key: PortId(row),
        label: "Float".into(),
        direction: PortDirection::Input,
        type_tag: "Float".into(),
        slot: PortSlot::Local {
            offset: [0.0, 34.0 + row as f32 * 8.0],
            normal: [-1.0, 0.0],
        },
    }));
    let edges = (0..WIRES).map(|index| {
        let from = PortRef::new(A, PortId((index / 25) as u64));
        let to = PortRef::new(B, PortId(((index / 25 + index % 25) % 40) as u64));
        let mut edge = GraphEdge::new(EdgeId(index as u64), from, to);
        edge.style.color = Color::from_srgb8(93, 166 + (index % 60) as u8, 204, 175);
        edge.style.width = 1.5;
        edge
    });
    let snapshot = GraphSnapshot::new([source, target], edges, []).unwrap();
    let mut graph = GraphController::new(
        snapshot,
        Rect::new(0.0, 0.0, 512.0, 448.0),
        GraphConfig::default(),
    )
    .unwrap();
    assert!(graph.set_view([256.0, 224.0], 1.0));
    graph
}

#[test]
fn shader_graph_1000_wires_cpu_draw_budget() {
    let graph = stress_graph();
    assert_eq!(graph.snapshot().edges().len(), WIRES);
    let mut output = GraphRenderOutput::default();
    build_graph_scene(&graph, &GraphPaint::default(), WIRE_MATERIAL, &mut output);
    assert_eq!(output.wire_batches().len(), 1);
    let mesh = output.wire_mesh();
    assert!(mesh.indices.len() >= WIRES * 6);
    let mut list = DrawList::new();
    output.emit_wire_layer(&mut list, WIRE_MATERIAL);
    assert!(list.commands().len() <= 8);
    let commands: Vec<_> = list
        .commands()
        .iter()
        .filter(|cmd| matches!(cmd, DrawCmd::CustomMaterial { .. }))
        .collect();
    assert_eq!(commands.len(), 1);
    assert!(
        !list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::GlyphRun { .. }))
    );
    assert!(
        mesh.indices
            .iter()
            .all(|&index| (index as usize) < mesh.vertices.len())
    );
    let mut packed = Vec::new();
    output.write_stroke_upload(&mut packed);
    assert_eq!(
        packed.len(),
        24 * mesh.vertices.len() + 4 * mesh.indices.len()
    );
    for [index, parameter] in [[0, 50], [499, 25], [999, 75]] {
        let cubic = graph.geometry().wire(EdgeId(index)).unwrap().cubic;
        let point = sample_cubic_at_t(cubic, parameter as f32 / 100.0).point;
        assert!(hit_test_cubic(cubic, point, 0.25, 0.001).is_some());
        assert!(mesh_covers(mesh, point), "emitted wire misses {point:?}");
    }
}

#[test]
fn analytic_wires_and_cards_sandwich_retained_widgets_without_a_cpu_wire_mesh() {
    const CURVE: MaterialId = MaterialId(5);
    const RETAINED: Color = Color::WHITE;
    let mut graph = stress_graph();
    let paint = GraphPaint {
        show_grid: false,
        ..GraphPaint::default()
    };
    let renderer = GraphWirePaint::Analytic {
        curve: CURVE,
        stroke: WIRE_MATERIAL,
    };
    let mut output = GraphRenderOutput::default();
    build_graph_sandwich(&graph, &paint, renderer, &mut output, |draw, widget| {
        assert_eq!(widget.opacity, 1.0);
        assert!(!widget.labels.is_empty());
        draw.push_quad(
            widget.card(A).unwrap(),
            RETAINED,
            BorderWidths::default(),
            1.0,
            QuadPaint::default(),
        );
    });
    assert!(output.wire_mesh().indices.is_empty());
    assert!(output.wire_mesh().vertices.is_empty());
    let list = output.draw_list();
    let commands = list.commands();
    let retained = commands
        .iter()
        .position(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == RETAINED))
        .unwrap();
    let first_port = commands
        .iter()
        .position(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == paint.port))
        .unwrap();
    assert!(retained < first_port);
    let curves = commands.iter().enumerate().filter_map(|(index, command)| {
        if let DrawCmd::CustomMaterial {
            material: CURVE,
            payload,
            vertex_count: 4,
            ..
        } = command
        {
            assert!(index < retained);
            assert_eq!(
                list.material_payload(*payload).unwrap().len(),
                SdfCurveInstance::BYTE_SIZE
            );
            Some(index)
        } else {
            None
        }
    });
    assert_eq!(curves.count(), WIRES);

    assert!(graph.set_view([256.0, 224.0], 0.4));
    build_graph_sandwich(&graph, &paint, renderer, &mut output, |_, widget| {
        assert!((widget.opacity - 0.5).abs() < 1e-6);
    });
    assert!(graph.set_view([256.0, 224.0], 0.349));
    build_graph_sandwich(&graph, &paint, renderer, &mut output, |_, _| {
        panic!("schematic cards do not lay out or shape detail widgets");
    });
    assert!(output.labels().is_empty());
    assert!(output.draw_list().glyphs().is_empty());
}

fn mesh_covers(mesh: &fret_canvas::StrokeMesh, point: [f32; 2]) -> bool {
    mesh.indices.as_chunks::<3>().0.iter().any(|tri| {
        let [a, b, c] = tri.map(|index| mesh.vertices[index as usize].position);
        let side = |a: [f32; 2], b: [f32; 2]| {
            (b[0] - a[0]) * (point[1] - a[1]) - (b[1] - a[1]) * (point[0] - a[0])
        };
        let sides = [side(a, b), side(b, c), side(c, a)];
        sides.into_iter().all(|side| side >= 0.0) || sides.into_iter().all(|side| side <= 0.0)
    })
}

fn shader_blueprint() -> UiBlueprint {
    parse_blueprint(
        r#"@fret(1)
struct GraphPort {
    node: u64,
    port: u64,
}

struct GraphPreview {
    state: String,
    fixed: GraphPort,
    target: GraphPort?,
    replacing: u64?,
    reason: String?,
    cubic: List<List<Number>>,
}

struct GraphState {
    lod: String,
    zoom: Number,
    selection_count: u64,
    active_descendant: u64?,
    active_descendant_name: String?,
    active_port: GraphPort?,
    active_port_name: String?,
    hovered_port: GraphPort?,
    preview: GraphPreview?,
}

extern readonly graph_state: GraphState? = "shader.graph"

export component Shader() wraps headless::GraphCanvas {
    render_slot &graph(w: 600px, h: 200px, a11y_label: "Shader graph")
}
"#,
    )
    .unwrap()
}

#[test]
fn graph_projection_mount_publishes_hover_selection_preview_and_lod() {
    let tags: Vec<_> = CONTROL_TAGS
        .iter()
        .copied()
        .chain([GRAPH_CANVAS_TAG])
        .collect();
    let compiled = shader_blueprint().compile(&tags).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("shader.graph");
    let mut mounted = compiled
        .mount(
            &mut tree,
            &mut store,
            "Shader",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut base = BaseRuntime::default();
    base.attach(&mut tree, &mut store, &mounted).unwrap();
    let root = mounted.named_node("graph").unwrap();
    assert_eq!(mounted.tag(root), Some(GRAPH_CANVAS_TAG.tag));
    let mut binding = GraphMount::bind(&mut tree, &store, &mounted, root, path).unwrap();
    let mut graph = make_shader_graph(3, Rect::new(0.0, 0.0, 600.0, 200.0));
    graph.set_view([300.0, 100.0], 1.0);
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };
    send(&mut graph, press([48.0, 30.0]), &ShaderRules, &mut host);
    send(&mut graph, release([48.0, 30.0]), &ShaderRules, &mut host);
    let start = port(&graph, C, FLOAT_OUT);
    let end = port(&graph, A, FLOAT_IN);
    send(&mut graph, press(start), &ShaderRules, &mut host);
    send(&mut graph, movement(end), &ShaderRules, &mut host);
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    base.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert_eq!(
        tree.state_attr(root, "data-graph-connection"),
        Some("rejected")
    );
    assert_eq!(tree.state_attr(root, "data-graph-port-hover"), Some("true"));
    let state = store.get(path).unwrap().as_object().unwrap();
    assert_eq!(state["selection_count"], UiValue::U64(1));
    assert_eq!(
        state["hovered_port"].as_object().unwrap()["node"],
        UiValue::U64(A.0)
    );
    assert_eq!(
        state["preview"].as_object().unwrap()["state"].as_str(),
        Some("rejected")
    );
    let revision = store.revision(path);
    let (_, allocations) = measure_allocations(|| {
        for _ in 0..120 {
            assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(store.revision(path), revision);
    let preview_before = store.get(path).unwrap().as_object().unwrap()["preview"].clone();
    send(
        &mut graph,
        movement([end[0] + 2.0, end[1]]),
        &ShaderRules,
        &mut host,
    );
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    assert_ne!(store.revision(path), revision);
    assert_ne!(
        store.get(path).unwrap().as_object().unwrap()["preview"],
        preview_before
    );
    assert_eq!(
        tree.state_attr(root, "data-graph-connection"),
        Some("rejected")
    );
    assert!(store.set(path, UiValue::Null));
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    assert_eq!(
        store.get(path).unwrap().as_object().unwrap()["preview"]
            .as_object()
            .unwrap()["state"]
            .as_str(),
        Some("rejected")
    );
    send(
        &mut graph,
        GraphInput::Key {
            key: fret_core::KeyCode::Escape,
            modifiers: fret_core::Modifiers::default(),
            pressed: true,
        },
        &ShaderRules,
        &mut host,
    );
    assert!(graph.set_view([300.0, 100.0], 0.2));
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    assert_eq!(tree.state_attr(root, "data-graph-lod"), Some("overview"));
    assert_eq!(tree.state_attr(root, "data-graph-connection"), None);
    let state = store.get(path).unwrap().as_object().unwrap();
    assert_eq!(state["zoom"], UiValue::F64(0.2));
    assert_eq!(state["preview"], UiValue::Null);
    assert!(graph.set_view([300.0, 100.0], 1.0));
    send(&mut graph, press(start), &ShaderRules, &mut host);
    let delta = mounted.unmount(&mut tree, &mut store);
    assert!(
        binding
            .sync(&mut graph, &mut tree, &mounted, &delta, &mut host)
            .unwrap()
    );
    assert!(!binding.publish(&graph, &mut tree, &mut store, &mounted));
    assert!(graph.connection_preview().is_none());
    assert_eq!(host.phases.last(), Some(&EditPhase::Cancel));
}

#[test]
fn graph_projection_tracks_tab_active_descendant_without_selection_count_change() {
    let tags: Vec<_> = CONTROL_TAGS
        .iter()
        .copied()
        .chain([GRAPH_CANVAS_TAG])
        .collect();
    let compiled = shader_blueprint().compile(&tags).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("shader.graph");
    let mut mounted = compiled
        .mount(
            &mut tree,
            &mut store,
            "Shader",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut base = BaseRuntime::default();
    base.attach(&mut tree, &mut store, &mounted).unwrap();
    let root = mounted.named_node("graph").unwrap();
    let binding = GraphMount::bind(&mut tree, &store, &mounted, root, path).unwrap();
    let mut graph = make_shader_graph(3, Rect::new(0.0, 0.0, 600.0, 200.0));
    let mut announcements = tree.subscribe_a11y_announcements(mounted.root());
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };

    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    base.flush(&mut tree, &mut store, &mut mounted).unwrap();
    assert!(announcements.pull(&tree).is_empty());
    for (id, name) in [(0, "UV Scale"), (1, "Texture Sample")] {
        let before = store.revision(path).unwrap();
        assert!(
            graph
                .handle_input(
                    GraphInput::Key {
                        key: fret_core::KeyCode::Tab,
                        modifiers: fret_core::Modifiers::default(),
                        pressed: true,
                    },
                    &ShaderRules,
                    &mut host,
                )
                .unwrap()
        );
        let projection = fret_graph::GraphProjection::read(&graph);
        assert_eq!(projection.selection_count, 1);
        assert_eq!(projection.active_node, Some(GraphNodeId(id)));
        assert_eq!(projection.active_node_name.as_deref(), Some(name));
        assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
        base.flush(&mut tree, &mut store, &mut mounted).unwrap();
        assert!(store.revision(path).unwrap() > before);
        let state = store.get(path).unwrap().as_object().unwrap();
        assert_eq!(state["selection_count"], UiValue::U64(1));
        assert_eq!(state["active_descendant"], UiValue::U64(id));
        assert_eq!(state["active_descendant_name"].as_str(), Some(name));
        assert_eq!(
            tree.state_attr(root, "data-graph-active-descendant"),
            Some(id.to_string().as_str())
        );
        let messages = announcements.pull(&tree);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, format!("Active node: {name}"));
    }

    assert!(
        graph
            .handle_input(
                GraphInput::Key {
                    key: fret_core::KeyCode::Character("]".into()),
                    modifiers: fret_core::Modifiers::default(),
                    pressed: true,
                },
                &ShaderRules,
                &mut host
            )
            .unwrap()
    );
    let projection = fret_graph::GraphProjection::read(&graph);
    assert_eq!(
        projection.active_port,
        Some(PortRef::new(GraphNodeId(1), FLOAT_IN))
    );
    assert_eq!(projection.active_port_name.as_deref(), Some("Float"));
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    base.flush(&mut tree, &mut store, &mut mounted).unwrap();
    let state = store.get(path).unwrap().as_object().unwrap();
    assert_eq!(
        state["active_port"].as_object().unwrap()["port"],
        UiValue::U64(FLOAT_IN.0)
    );
    assert_eq!(state["active_port_name"].as_str(), Some("Float"));
    let messages = announcements.pull(&tree);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "Active port: Float");
    let revision = store.revision(path);
    assert!(binding.publish(&graph, &mut tree, &mut store, &mounted));
    assert_eq!(store.revision(path), revision);
    assert!(announcements.pull(&tree).is_empty());
}

#[test]
fn mounted_graph_exposes_active_node_and_port_to_accessibility_until_they_disappear() {
    let compiled = shader_blueprint().compile(&[GRAPH_CANVAS_TAG]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("shader.graph");
    let mut mounted = compiled
        .mount(
            &mut tree,
            &mut store,
            "Shader",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut base = BaseRuntime::default();
    base.attach(&mut tree, &mut store, &mounted).unwrap();
    let root = mounted.named_node("graph").unwrap();
    let binding = GraphMount::bind(&mut tree, &store, &mounted, root, path).unwrap();
    let mut announcements = tree.subscribe_a11y_announcements(mounted.root());
    let mut graph = make_shader_graph(1, Rect::new(0.0, 0.0, 600.0, 200.0));
    let mut host = ShaderHost {
        document: graph.snapshot().clone(),
        phases: Vec::new(),
        undo: Vec::new(),
    };
    let mut publish = |graph: &GraphController, tree: &mut UiTree, expected| {
        assert!(binding.publish(graph, tree, &mut store, &mounted));
        base.flush(tree, &mut store, &mut mounted).unwrap();
        let semantics = tree.semantic_node(root).unwrap();
        assert_eq!(semantics.role, fret_core::semantics::SemanticsRole::Group);
        assert_eq!(semantics.label.as_deref(), Some("Shader graph"));
        assert_eq!(semantics.description.as_deref(), expected);
    };
    publish(&graph, &mut tree, None);
    for (key, description, announcement, active_port) in [
        (
            fret_core::KeyCode::Tab,
            "Active node: UV Scale",
            "Active node: UV Scale",
            None,
        ),
        (
            fret_core::KeyCode::Character("]".into()),
            "Active node: UV Scale. Active port: Float",
            "Active port: Float",
            Some("0:1"),
        ),
        (
            fret_core::KeyCode::Character("]".into()),
            "Active node: UV Scale. Active port: Float",
            "Active port: Float",
            Some("0:2"),
        ),
    ] {
        send(
            &mut graph,
            GraphInput::Key {
                key,
                modifiers: Default::default(),
                pressed: true,
            },
            &ShaderRules,
            &mut host,
        );
        publish(&graph, &mut tree, Some(description));
        assert_eq!(
            tree.state_attr(root, "data-graph-active-descendant"),
            Some("0")
        );
        assert_eq!(tree.state_attr(root, "data-graph-active-port"), active_port);
        let messages = announcements.pull(&tree);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, announcement);
        publish(&graph, &mut tree, Some(description));
        assert!(announcements.pull(&tree).is_empty());
    }

    assert!(graph.set_view([76.0, 66.0], 0.35));
    publish(
        &graph,
        &mut tree,
        Some("Active node: UV Scale. Active port: Float"),
    );
    assert_eq!(tree.state_attr(root, "data-graph-active-port"), Some("0:2"));
    assert!(announcements.pull(&tree).is_empty());

    let node = GraphNode::new(A, "UV Transform", [20.0, 20.0], [112.0, 92.0]);
    let without_port = GraphSnapshot::new([node], [], []).unwrap();
    graph.replace_snapshot(without_port, &mut host).unwrap();
    publish(&graph, &mut tree, Some("Active node: UV Transform"));
    assert_eq!(tree.state_attr(root, "data-graph-active-port"), None);
    let messages = announcements.pull(&tree);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "Active node: UV Transform");

    graph
        .replace_snapshot(GraphSnapshot::default(), &mut host)
        .unwrap();
    publish(&graph, &mut tree, None);
    assert_eq!(tree.state_attr(root, "data-graph-active-descendant"), None);
    assert!(announcements.pull(&tree).is_empty());
}

fn stroke_shader() -> String {
    format!("{}\n{STROKE_SHADER_WGSL}", fret_render::QUAD_SHADER_PRELUDE)
}

#[test]
fn wire_shaders_validate_without_an_adapter() {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    for source in [
        stroke_shader(),
        format!(
            "{}\n{CURVE_SDF_SHADER_WGSL}",
            fret_render::QUAD_SHADER_PRELUDE
        ),
    ] {
        let module = wgsl::parse_str(&source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
    }
}

#[cfg(all(target_os = "macos", feature = "gpu-tests"))]
#[test]
fn shader_graph_1000_wires_gpu_draw_budget() {
    metal::render_wire_budget(&stress_graph(), &stroke_shader());
}
