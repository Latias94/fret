mod support;

use fret_core::{EditPhase, TransactionSink};
use fret_graph::{
    ConnectionRejectReason, ConnectionTarget, EdgeDraft, EdgeId, GraphConfig, GraphController,
    GraphEdge, GraphGroup, GraphHit, GraphInput, GraphLayoutEdge, GraphLayoutNode,
    GraphLayoutSolver, GraphLodConfig, GraphNode, GraphNodeId, GraphPoint, GraphSnapshot,
    GraphTransaction, GraphValidator, GroupId, LayeredLayoutSolver, PortDirection, PortId, PortRef,
    PortSide, PortSlot, PortSpec,
};
use fret_render::Rect;
use fret_test::measure_allocations;
use support::{MOUSE, movement, press, release, screen, send};

const PANE: Rect = Rect::new(10.0, 20.0, 160.0, 120.0);
const SOURCE: GraphNodeId = GraphNodeId(1);
const TARGET: GraphNodeId = GraphNodeId(2);
const OTHER: GraphNodeId = GraphNodeId(3);
const WIRE: EdgeId = EdgeId(1);
const PORT: PortId = PortId(1);
const GROUP: GroupId = GroupId(1);

struct Rules;

impl GraphValidator for Rules {
    fn can_connect(
        &self,
        _: &GraphSnapshot,
        draft: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        if draft.to.node == OTHER {
            Err(ConnectionRejectReason::TypeMismatch)
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Host(Vec<GraphTransaction>);

impl TransactionSink<GraphTransaction> for Host {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(&mut self, tx: GraphTransaction) -> Result<(), Self::Rejection> {
        self.0.push(tx);
        Ok(())
    }
}

fn card(id: GraphNodeId, position: GraphPoint) -> GraphNode {
    GraphNode::new(id, "Card", position, [30.0, 40.0])
}

fn port(key: PortId, direction: PortDirection, slot: PortSlot) -> PortSpec {
    PortSpec {
        key,
        direction,
        slot,
        label: "Signal".into(),
        type_tag: "signal".into(),
    }
}

fn terminal(id: GraphNodeId, position: GraphPoint, direction: PortDirection) -> GraphNode {
    let mut node = card(id, position);
    let side = if direction == PortDirection::Output {
        PortSide::Right
    } else {
        PortSide::Left
    };
    node.ports.push(port(
        PORT,
        direction,
        PortSlot::Anchored {
            side,
            fraction: 0.5,
        },
    ));
    node
}

fn edge(id: EdgeId, from: GraphNodeId, to: GraphNodeId) -> GraphEdge {
    GraphEdge::new(id, PortRef::new(from, PORT), PortRef::new(to, PORT))
}

fn controller(snapshot: GraphSnapshot) -> GraphController {
    let config = GraphConfig {
        lod: GraphLodConfig::new(0.6, 0.35).unwrap(),
        ..GraphConfig::default()
    };
    let mut graph = GraphController::new(snapshot, PANE, config).unwrap();
    assert!(graph.set_view([90.0, 80.0], 1.0));
    graph
}

#[test]
fn viewport_culls_geometry_in_paint_order_and_picks_overhanging_ports() {
    let upper = GraphNodeId(8);
    let overhang = GraphNodeId(9);
    let far = GraphNodeId(10);
    let mut overhanging_card = card(overhang, [736.0, 100.0]);
    let local = PortSlot::Local {
        offset: [-563.0, -25.0],
        normal: [-1.0, 0.0],
    };
    let last = PortId(0);
    overhanging_card.ports.extend([
        port(PORT, PortDirection::Input, local),
        port(last, PortDirection::Input, local),
    ]);
    let mut hidden = terminal(far, [35.0, 46.0], PortDirection::Input);
    hidden.group = Some(GROUP);
    let nodes = [
        card(upper, [30.0, 40.0]),
        card(OTHER, [30.0, 40.0]),
        overhanging_card,
        hidden,
        terminal(SOURCE, [-1050.0, 67.0], PortDirection::Output),
        terminal(TARGET, [1060.0, 67.0], PortDirection::Input),
    ];
    let second = EdgeId(2);
    let snapshot = GraphSnapshot::new(
        nodes
            .into_iter()
            .chain((11..1011).map(|key| card(GraphNodeId(key), [key as f32 * 600.0, 1000.0]))),
        [edge(second, SOURCE, TARGET), edge(WIRE, SOURCE, TARGET)],
        [GraphGroup {
            id: GROUP,
            title: "Hidden members".into(),
            rect: Rect::new(20.0, 32.0, 120.0, 110.0),
            padding: 0.0,
            collapsed: true,
        }],
    )
    .unwrap();
    let mut graph = controller(snapshot);
    assert_eq!(
        graph
            .visible_nodes()
            .map(|(node, _)| node.id)
            .collect::<Vec<_>>(),
        [OTHER, upper]
    );
    assert_eq!(
        graph
            .visible_wires(0.0)
            .map(|(edge, _)| edge.id)
            .collect::<Vec<_>>(),
        [WIRE, second]
    );
    assert_eq!(
        graph
            .visible_ports()
            .map(|(node, port, anchor)| (node.id, port.key, anchor.point))
            .collect::<Vec<_>>(),
        [
            (overhang, PORT, [173.0, 75.0]),
            (overhang, last, [173.0, 75.0]),
        ]
    );
    assert_eq!(
        graph.hit_test([169.0, 75.0]),
        GraphHit::Port(PortRef::new(overhang, last))
    );
    assert_eq!(graph.hit_test([171.0, 75.0]), GraphHit::Canvas);
    assert_eq!(graph.hit_test([45.0, 50.0]), GraphHit::NodeHeader(upper));
    assert_eq!(graph.hit_test([100.0, 87.0]), GraphHit::Edge(second));
    assert_eq!(graph.hit_test([100.0, 50.0]), GraphHit::Group(GROUP));

    let (_, allocations) = measure_allocations(|| {
        for _ in 0..20 {
            assert_eq!(graph.visible_nodes().count(), 2);
            assert_eq!(graph.visible_wires(0.0).count(), 2);
            assert_eq!(graph.visible_ports().count(), 2);
            assert_eq!(graph.hit_test([100.0, 87.0]), GraphHit::Edge(second));
        }
    });
    assert_eq!(allocations, 0);
    assert!(graph.set_view([90.0, 80.0], 0.25));
    assert_eq!(graph.visible_ports().count(), 0);
}

#[test]
fn point_hit_preserves_port_radius_at_a_spatial_cell_boundary() {
    let pane = Rect::new(0.0, 0.0, 128.0, 128.0);
    let node = terminal(TARGET, [-1e-8, 20.0], PortDirection::Input);
    let snapshot = GraphSnapshot::new([node], [], []).unwrap();
    let mut graph = GraphController::new(snapshot, pane, GraphConfig::default()).unwrap();
    assert!(graph.set_view([64.0, 64.0], 1.0));
    assert_eq!(
        graph.hit_test([graph.port_radius(), 40.0]),
        GraphHit::Port(PortRef::new(TARGET, PORT))
    );
}

#[test]
fn explicit_port_rejection_takes_priority_over_magnetic_snap() {
    let snapshot = GraphSnapshot::new(
        [
            terminal(SOURCE, [20.0, 40.0], PortDirection::Output),
            terminal(OTHER, [126.0, 40.0], PortDirection::Input),
            terminal(TARGET, [132.0, 40.0], PortDirection::Input),
        ],
        [],
        [],
    )
    .unwrap();
    let mut graph = controller(snapshot);
    let mut host = Host::default();
    send(&mut graph, press([50.0, 60.0]), &Rules, &mut host);
    send(&mut graph, movement([126.0, 60.0]), &Rules, &mut host);
    assert_eq!(
        graph.connection_preview().unwrap().target,
        Some(ConnectionTarget::Rejected {
            port: PortRef::new(OTHER, PORT),
            reason: ConnectionRejectReason::TypeMismatch,
        })
    );
    send(&mut graph, movement([120.0, 60.0]), &Rules, &mut host);
    let preview = graph.connection_preview().unwrap();
    assert_eq!(
        preview.target.as_ref().map(ConnectionTarget::port),
        Some(PortRef::new(TARGET, PORT))
    );
    assert_eq!(preview.cubic[3], [132.0, 60.0]);
    send(&mut graph, release([120.0, 60.0]), &Rules, &mut host);
    assert_eq!(
        host.0.iter().map(|tx| tx.phase).collect::<Vec<_>>(),
        [EditPhase::Begin, EditPhase::Live, EditPhase::Commit]
    );
    assert!(host.0.iter().all(|tx| tx.id == host.0[0].id));
}

#[test]
fn live_group_drag_and_cancel_refresh_every_spatial_layer() {
    let mut source = terminal(SOURCE, [35.0, 60.0], PortDirection::Output);
    let mut target = terminal(TARGET, [105.0, 60.0], PortDirection::Input);
    source.group = Some(GROUP);
    target.group = Some(GROUP);
    let snapshot = GraphSnapshot::new(
        [source, target],
        [edge(WIRE, SOURCE, TARGET)],
        [GraphGroup {
            id: GROUP,
            title: "Group".into(),
            rect: Rect::new(24.0, 50.0, 116.0, 88.0),
            padding: 0.0,
            collapsed: false,
        }],
    )
    .unwrap();
    let mut graph = controller(snapshot.clone());
    let mut host = Host::default();
    assert_eq!(graph.hit_test([28.0, 70.0]), GraphHit::Group(GROUP));
    send(&mut graph, press([28.0, 70.0]), &Rules, &mut host);
    send(&mut graph, movement([728.0, 70.0]), &Rules, &mut host);
    assert_eq!(graph.visible_nodes().count(), 0);
    assert_eq!(graph.visible_ports().count(), 0);
    assert_eq!(graph.visible_wires(0.0).count(), 0);
    assert_eq!(graph.hit_test([28.0, 70.0]), GraphHit::Canvas);
    assert!(graph.advance_auto_pan(0.5, &Rules, &mut host).unwrap());
    assert_eq!(graph.view().center(), [111.0, 80.0]);
    send(
        &mut graph,
        GraphInput::PointerCancel { pointer: MOUSE },
        &Rules,
        &mut host,
    );
    assert_eq!(graph.snapshot(), &snapshot);
    assert_eq!(graph.visible_nodes().count(), 2);
    assert_eq!(graph.visible_ports().count(), 2);
    assert_eq!(graph.visible_wires(0.0).count(), 1);
    assert_eq!(
        graph.hit_test(screen(&graph, [28.0, 110.0])),
        GraphHit::Canvas
    );
    assert_eq!(
        graph.hit_test(screen(&graph, [45.0, 110.0])),
        GraphHit::Group(GROUP)
    );
    assert_eq!(
        host.0.iter().map(|tx| tx.phase).collect::<Vec<_>>(),
        [
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Live,
            EditPhase::Cancel,
        ]
    );
    assert!(host.0.iter().all(|tx| tx.id == host.0[0].id));
}

#[test]
fn auto_pan_preserves_the_long_axis_band_and_fractional_world_center() {
    let pane = Rect::new(40.0, 30.0, 160.0, 24.0);
    let mut graph =
        GraphController::new(GraphSnapshot::default(), pane, GraphConfig::default()).unwrap();
    let center_x = 16_777_216.5;
    assert!(graph.set_view([center_x, 0.0], 4.0));
    let mut host = Host::default();
    send(&mut graph, press([120.0, 42.0]), &Rules, &mut host);
    send(&mut graph, movement([184.0, 42.0]), &Rules, &mut host);
    assert!(graph.advance_auto_pan(0.5, &Rules, &mut host).unwrap());
    assert_eq!(graph.view().center(), [center_x + 2.625, 0.0]);
    assert!(host.0.is_empty());
}

#[test]
fn layered_layout_is_stable_and_keeps_feedback_cycles_together() {
    let free = GraphNodeId(4);
    let sink = GraphNodeId(5);
    let nodes = [sink, TARGET, free, OTHER, SOURCE].map(|id| GraphLayoutNode {
        id,
        bounds: Rect::new(654.0, -80.0, 10.0 * id.0 as f32, 15.0),
    });
    let edges = [
        (SOURCE, TARGET),
        (TARGET, OTHER),
        (OTHER, TARGET),
        (OTHER, sink),
        (SOURCE, sink),
        (SOURCE, TARGET),
        (sink, sink),
    ]
    .map(|(from, to)| GraphLayoutEdge { from, to });
    let solver = LayeredLayoutSolver {
        origin: [10.0, 20.0],
        layer_gap: 5.0,
        node_gap: 3.0,
    };
    let placed = solver.solve(&nodes, &edges).unwrap();
    let mut reversed_nodes = nodes;
    reversed_nodes.reverse();
    let mut reversed_edges = edges;
    reversed_edges.reverse();
    assert_eq!(
        solver.solve(&reversed_nodes, &reversed_edges).unwrap(),
        placed
    );
    assert_eq!(
        placed
            .iter()
            .map(|node| (node.id, node.bounds))
            .collect::<Vec<_>>(),
        [
            (SOURCE, Rect::new(10.0, 20.0, 10.0, 15.0)),
            (TARGET, Rect::new(55.0, 20.0, 20.0, 15.0)),
            (OTHER, Rect::new(55.0, 38.0, 30.0, 15.0)),
            (free, Rect::new(10.0, 38.0, 40.0, 15.0)),
            (sink, Rect::new(90.0, 20.0, 50.0, 15.0)),
        ]
    );
    assert!(solver.solve(&[nodes[0], nodes[0]], &edges).is_none());

    let snapshot = GraphSnapshot::new([card(SOURCE, [50.0, 70.0])], [], []).unwrap();
    let graph = controller(snapshot.clone());
    assert_eq!(
        graph.solve_layout(&solver).unwrap()[0].bounds,
        Rect::new(10.0, 20.0, 30.0, 40.0)
    );
    assert_eq!(graph.snapshot(), &snapshot);
}
