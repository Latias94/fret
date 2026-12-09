mod support;

use std::collections::{BTreeMap, BTreeSet};

use fret_canvas::sample_cubic_at_t;
use fret_core::{
    EditPhase, InputDeviceId, Modifiers, PointerButton, PointerId, TransactionId, TransactionSink,
};
use fret_graph::{
    ConnectionRejectReason, ConnectionTarget, EdgeDraft, EdgeEnd, EdgeId, GraphConfig,
    GraphController, GraphEdge, GraphEdit, GraphGroup, GraphHit, GraphInput, GraphLabelKind,
    GraphNode, GraphNodeId, GraphPaint, GraphRenderOutput, GraphSelectId, GraphSnapshot,
    GraphTransaction, GraphValidator, GroupId, PortDirection, PortId, PortRef, PortSide, PortSlot,
    PortSpec, SelectionOverlay, SelectionTool, build_graph_scene,
    geometry::{group_rect, port_anchor},
};
use fret_render::{DrawCmd, MaterialId, Rect};
use support::{MOUSE, movement, press, release, screen, send};

const ENTRY: GraphNodeId = GraphNodeId(1);
const IDLE: GraphNodeId = GraphNodeId(2);
const WALK: GraphNodeId = GraphNodeId(3);
const RUN: GraphNodeId = GraphNodeId(4);
const JUMP: GraphNodeId = GraphNodeId(5);
const EXIT: GraphNodeId = GraphNodeId(6);
const STATE: PortId = PortId(1);
const LOCOMOTION: GroupId = GroupId(1);

#[derive(Debug)]
struct StateMachine;

impl GraphValidator for StateMachine {
    fn can_connect(
        &self,
        graph: &GraphSnapshot,
        draft: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        if draft.from.node == EXIT || draft.to.node == ENTRY {
            return Err(ConnectionRejectReason::Direction);
        }
        if graph.edges().any(|edge| {
            Some(edge.id) != draft.replacing && edge.from() == draft.from && edge.to() == draft.to
        }) {
            return Err(ConnectionRejectReason::Duplicate);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
struct StateLayout {
    positions: BTreeMap<GraphNodeId, [f32; 2]>,
    group: Rect,
}

impl StateLayout {
    fn from_graph(graph: &GraphSnapshot) -> Self {
        Self {
            positions: graph.nodes().map(|node| (node.id, node.position)).collect(),
            group: graph.group(LOCOMOTION).unwrap().rect,
        }
    }
}

#[derive(Debug)]
struct AnimationHost {
    layout: StateLayout,
    transitions: BTreeMap<EdgeId, GraphEdge>,
    undo: Vec<GraphTransaction>,
    phases: Vec<(TransactionId, EditPhase)>,
    active: Option<TransactionId>,
    reject_commit: bool,
    reject_live: bool,
}

impl AnimationHost {
    fn new(graph: &GraphSnapshot) -> Self {
        Self {
            layout: StateLayout::from_graph(graph),
            transitions: graph.edges().map(|edge| (edge.id, edge.clone())).collect(),
            undo: Vec::new(),
            phases: Vec::new(),
            active: None,
            reject_commit: false,
            reject_live: false,
        }
    }
}

impl TransactionSink<GraphTransaction> for AnimationHost {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(&mut self, tx: GraphTransaction) -> Result<(), Self::Rejection> {
        self.phases.push((tx.id, tx.phase));
        match tx.phase {
            EditPhase::Begin => {
                assert!(self.active.replace(tx.id).is_none());
                return Ok(());
            }
            EditPhase::Live => {
                assert_eq!(self.active, Some(tx.id));
                return if self.reject_live {
                    Err("preview rejected")
                } else {
                    Ok(())
                };
            }
            EditPhase::Commit | EditPhase::Cancel => assert_eq!(self.active.take(), Some(tx.id)),
        }
        if tx.phase == EditPhase::Cancel {
            return Ok(());
        }
        match &tx.edit {
            GraphEdit::MoveNodes { nodes, delta } | GraphEdit::MoveGroup { nodes, delta, .. } => {
                let mut pending = Vec::new();
                for (index, node) in nodes.iter().enumerate() {
                    assert_eq!(self.layout.positions[&node.node], node.before);
                    if self.reject_commit && index == 1 {
                        return Err("second state is locked by the host");
                    }
                    pending.push((node.node, node.after(*delta)));
                }
                if let GraphEdit::MoveGroup { before, .. } = tx.edit {
                    assert_eq!(self.layout.group, before);
                    self.layout.group.x += delta[0];
                    self.layout.group.y += delta[1];
                }
                self.layout.positions.extend(pending);
            }
            GraphEdit::Connect {
                original: Some(original),
                candidate: Some(candidate),
                ..
            } => {
                let transition = self.transitions.get_mut(&original.id).unwrap();
                assert_eq!(transition, original);
                transition.from_node = candidate.from.node;
                transition.from_port = candidate.from.port;
                transition.to_node = candidate.to.node;
                transition.to_port = candidate.to.port;
            }
            _ => return Err("unsupported animation edit"),
        }
        self.undo.push(tx);
        Ok(())
    }
}

fn fixture() -> (GraphController, AnimationHost) {
    let nodes = [
        (ENTRY, "Entry", [20.0, 165.0], PortSide::Right, None),
        (
            IDLE,
            "Idle",
            [160.0, 170.0],
            PortSide::Right,
            Some(LOCOMOTION),
        ),
        (
            WALK,
            "Walk",
            [360.0, 170.0],
            PortSide::Left,
            Some(LOCOMOTION),
        ),
        (RUN, "Run", [540.0, 95.0], PortSide::Left, None),
        (JUMP, "Jump", [540.0, 260.0], PortSide::Left, None),
        (EXIT, "Exit", [690.0, 180.0], PortSide::Left, None),
    ]
    .map(|(id, title, position, side, group)| {
        let mut node = GraphNode::new(id, title, position, [95.0, 72.0]);
        node.group = group;
        node.ports.push(PortSpec {
            key: STATE,
            label: "Transition".into(),
            direction: PortDirection::Bidirectional,
            type_tag: "Transition".into(),
            slot: PortSlot::Anchored {
                side,
                fraction: 0.5,
            },
        });
        node
    });
    let edges = [
        (ENTRY, IDLE, "on enter"),
        (IDLE, WALK, "speed > 0"),
        (WALK, IDLE, "speed == 0"),
        (WALK, RUN, "speed > 4"),
        (RUN, JUMP, "jump pressed"),
        (JUMP, JUMP, "airborne"),
        (JUMP, EXIT, "on complete"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (from, to, label))| {
        let mut edge = GraphEdge::new(
            EdgeId(index as u64 + 1),
            PortRef::new(from, STATE),
            PortRef::new(to, STATE),
        );
        edge.label = label.into();
        edge.style.directed = true;
        edge
    });
    let snapshot = GraphSnapshot::new(
        nodes,
        edges,
        [GraphGroup {
            id: LOCOMOTION,
            title: "Locomotion".into(),
            rect: Rect::new(160.0, 170.0, 295.0, 72.0),
            padding: 16.0,
            collapsed: false,
        }],
    )
    .unwrap();
    let host = AnimationHost::new(&snapshot);
    let mut graph = GraphController::new(
        snapshot,
        Rect::new(0.0, 0.0, 840.0, 420.0),
        GraphConfig::default(),
    )
    .unwrap();
    assert!(graph.set_view([420.0, 210.0], 1.0));
    (graph, host)
}

fn port(graph: &GraphController, node: GraphNodeId) -> [f32; 2] {
    let snapshot = graph.snapshot();
    let anchor = port_anchor(
        snapshot.node(node).unwrap(),
        snapshot.port(PortRef::new(node, STATE)).unwrap(),
    );
    screen(graph, anchor.point)
}

#[test]
fn animation_transitions_share_curve_picking_and_batched_arrows() {
    let (mut graph, _) = fixture();
    let forward = graph.geometry().wire(EdgeId(2)).unwrap();
    let backward = graph.geometry().wire(EdgeId(3)).unwrap();
    assert_eq!(forward.cubic[0], port(&graph, IDLE));
    assert_eq!(forward.cubic[3], port(&graph, WALK));
    assert_eq!(backward.cubic[0], forward.cubic[3]);
    assert_eq!(backward.cubic[3], forward.cubic[0]);
    for (id, wire) in [(EdgeId(2), forward), (EdgeId(3), backward)] {
        let middle = sample_cubic_at_t(wire.cubic, 0.5).point;
        assert_eq!(graph.hit_test(screen(&graph, middle)), GraphHit::Edge(id));
        assert_eq!(
            wire.arrowhead(graph.view(), 11.0, 8.0).unwrap()[0],
            wire.cubic[3]
        );
    }
    let loop_wire = graph.geometry().wire(EdgeId(6)).unwrap();
    assert_eq!(loop_wire.cubic[0], loop_wire.cubic[3]);
    let apex = sample_cubic_at_t(loop_wire.cubic, 0.5).point;
    assert_eq!(
        graph.hit_test(screen(&graph, apex)),
        GraphHit::Edge(EdgeId(6))
    );
    let mut frame = GraphRenderOutput::default();
    build_graph_scene(&graph, &GraphPaint::default(), MaterialId(4), &mut frame);
    assert!(frame.labels().iter().any(|label| label.kind == GraphLabelKind::Edge(EdgeId(2)) && label.text == "speed > 0"));
    assert_eq!(frame.wire_batches().len(), 2);
    assert_eq!(frame.wire_batches()[1].indices.len(), 7 * 3);
    assert!(
        !frame
            .draw_list()
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::GlyphRun { .. }))
    );
    let forward_middle = sample_cubic_at_t(forward.cubic, 0.5).point;
    let backward_middle = sample_cubic_at_t(backward.cubic, 0.5).point;
    assert!(graph.set_view([420.0, 210.0], 0.25));
    assert_eq!(
        graph.hit_test(screen(&graph, forward_middle)),
        GraphHit::Edge(EdgeId(2))
    );
    assert_eq!(
        graph.hit_test(screen(&graph, backward_middle)),
        GraphHit::Edge(EdgeId(3))
    );
}

#[test]
fn reconnect_escape_capture_loss_and_invalid_drop_preserve_the_edge() {
    let (mut graph, mut host) = fixture();
    let before = graph.snapshot().clone();
    let edge = EdgeId(4);
    let at = port(&graph, RUN);
    for terminal in [
        GraphInput::Key {
            key: fret_core::KeyCode::Escape,
            modifiers: Modifiers::default(),
            pressed: true,
        },
        GraphInput::PointerCancel { pointer: MOUSE },
        release(port(&graph, ENTRY)),
    ] {
        send(
            &mut graph,
            GraphInput::Reconnect {
                pointer: MOUSE,
                position: at,
                edge,
                end: EdgeEnd::To,
            },
            &StateMachine,
            &mut host,
        );
        let mut target = port(&graph, JUMP);
        target[1] += 9.0;
        send(&mut graph, movement(target), &StateMachine, &mut host);
        let preview = graph.connection_preview().unwrap();
        assert_eq!(preview.replacing, Some(edge));
        assert!(
            matches!(&preview.target, Some(ConnectionTarget::Valid { draft, .. }) if draft.to.node == JUMP)
        );
        assert_eq!(preview.cubic[3], port(&graph, JUMP));
        assert_eq!(graph.snapshot(), &before);
        assert!(
            !graph
                .handle_input(
                    GraphInput::PointerCancel {
                        pointer: PointerId::Touch(99)
                    },
                    &StateMachine,
                    &mut host
                )
                .unwrap()
        );
        send(&mut graph, terminal, &StateMachine, &mut host);
        assert!(graph.connection_preview().is_none());
        assert_eq!(graph.snapshot(), &before);
        assert_eq!(host.transitions[&edge], *before.edge(edge).unwrap());
        assert_eq!(host.phases.last().unwrap().1, EditPhase::Cancel);
        assert!(host.undo.is_empty());
    }
    send(
        &mut graph,
        GraphInput::Reconnect {
            pointer: MOUSE,
            position: at,
            edge,
            end: EdgeEnd::To,
        },
        &StateMachine,
        &mut host,
    );
    let target = port(&graph, JUMP);
    send(&mut graph, release(target), &StateMachine, &mut host);
    assert_eq!(host.undo.len(), 1);
    assert_eq!(host.transitions[&edge].to_node, JUMP);
    assert_eq!(host.transitions[&edge].label, "speed > 4");
    assert_eq!(graph.snapshot(), &before);
    let canonical = GraphSnapshot::new(
        before.nodes().cloned(),
        host.transitions.values().cloned(),
        before.groups().cloned(),
    )
    .unwrap();
    graph.replace_snapshot(canonical, &mut host).unwrap();
    assert_eq!(graph.snapshot().edge(edge).unwrap().to_node, JUMP);
}

#[test]
fn marquee_lasso_toggle_and_multi_node_undo_are_atomic() {
    for reject in [false, true] {
        let (mut graph, mut host) = fixture();
        let before = graph.snapshot().clone();
        let idle = GraphSelectId::Node(IDLE);
        let walk = GraphSelectId::Node(WALK);
        send(&mut graph, press([150.0, 147.0]), &StateMachine, &mut host);
        send(
            &mut graph,
            movement([470.0, 250.0]),
            &StateMachine,
            &mut host,
        );
        assert!(matches!(
            graph.selection_overlay(),
            Some(SelectionOverlay::Marquee(_))
        ));
        send(
            &mut graph,
            release([470.0, 250.0]),
            &StateMachine,
            &mut host,
        );
        assert!(graph.selection().contains(idle) && graph.selection().contains(walk));
        let GraphInput::Press {
            pointer,
            button,
            position,
            modifiers,
            space_held,
            ..
        } = press([150.0, 147.0])
        else {
            unreachable!()
        };
        send(
            &mut graph,
            GraphInput::Press {
                pointer,
                button,
                position,
                modifiers,
                space_held,
                selection_tool: SelectionTool::Lasso,
            },
            &StateMachine,
            &mut host,
        );
        for point in [[470.0, 147.0], [470.0, 250.0], [150.0, 250.0]] {
            send(&mut graph, movement(point), &StateMachine, &mut host);
        }
        assert!(matches!(
            graph.selection_overlay(),
            Some(SelectionOverlay::Lasso(_))
        ));
        send(
            &mut graph,
            release([150.0, 147.0]),
            &StateMachine,
            &mut host,
        );
        assert!(graph.selection().contains(idle) && graph.selection().contains(walk));
        assert!(!graph.selection().contains(GraphSelectId::Node(RUN)));
        for modifiers in [
            Modifiers {
                shift: true,
                ..Default::default()
            },
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        ] {
            send(
                &mut graph,
                GraphInput::Press {
                    pointer: MOUSE,
                    button: PointerButton::Primary,
                    position: [200.0, 180.0],
                    modifiers,
                    space_held: false,
                    selection_tool: SelectionTool::Marquee,
                },
                &StateMachine,
                &mut host,
            );
            send(
                &mut graph,
                release([200.0, 180.0]),
                &StateMachine,
                &mut host,
            );
        }
        assert!(graph.selection().contains(idle) && graph.selection().contains(walk));
        host.reject_commit = reject;
        send(&mut graph, press([200.0, 180.0]), &StateMachine, &mut host);
        send(
            &mut graph,
            movement([210.0, 185.0]),
            &StateMachine,
            &mut host,
        );
        send(
            &mut graph,
            movement([225.0, 205.0]),
            &StateMachine,
            &mut host,
        );
        assert_eq!(
            graph.snapshot().node(IDLE).unwrap().position,
            [185.0, 195.0]
        );
        assert_eq!(
            graph.snapshot().node(WALK).unwrap().position,
            [385.0, 195.0]
        );
        assert_eq!(host.layout, StateLayout::from_graph(&before));
        let result = graph.handle_input(release([225.0, 205.0]), &StateMachine, &mut host);
        assert_eq!(
            host.phases.iter().map(|entry| entry.1).collect::<Vec<_>>(),
            [
                EditPhase::Begin,
                EditPhase::Live,
                EditPhase::Live,
                EditPhase::Commit
            ]
        );
        assert!(host.phases.iter().all(|entry| entry.0 == host.phases[0].0));
        assert!(host.active.is_none());
        if reject {
            assert_eq!(result, Err("second state is locked by the host"));
            assert_eq!(graph.snapshot(), &before);
            assert_eq!(host.layout, StateLayout::from_graph(&before));
            assert!(host.undo.is_empty());
        } else {
            assert_eq!(result, Ok(true));
            assert_eq!(host.layout, StateLayout::from_graph(graph.snapshot()));
            let [tx] = host.undo.as_slice() else {
                panic!("expected exactly one Undo entry")
            };
            let GraphEdit::MoveNodes { nodes, delta } = &tx.edit else {
                panic!("expected one batched move")
            };
            assert_eq!(*delta, [25.0, 25.0]);
            assert_eq!(
                nodes.iter().map(|node| node.node).collect::<Vec<_>>(),
                [IDLE, WALK]
            );
        }
    }
}

#[test]
fn pane_clip_bounds_wire_pick_and_captured_area_selection() {
    let pane = Rect::new(40.0, 30.0, 100.0, 100.0);
    let node = |id, position, size, side| {
        let mut node = GraphNode::new(id, "Node", position, size);
        node.ports.push(PortSpec {
            key: STATE,
            label: "".into(),
            direction: PortDirection::Bidirectional,
            type_tag: "Transition".into(),
            slot: PortSlot::Anchored {
                side,
                fraction: 0.5,
            },
        });
        node
    };
    let port = |id| PortRef::new(id, STATE);
    let crossing = EdgeId(1);
    let clipped = EdgeId(2);
    let snapshot = GraphSnapshot::new(
        [
            node(IDLE, [60.0, 45.0], [14.0, 12.0], PortSide::Left),
            node(WALK, [134.0, 45.0], [12.0, 12.0], PortSide::Right),
            node(RUN, [74.0, 90.0], [12.0, 8.0], PortSide::Right),
            node(JUMP, [162.0, 90.0], [12.0, 8.0], PortSide::Left),
            node(ENTRY, [142.0, 99.0], [2.0, 6.0], PortSide::Bottom),
            node(EXIT, [142.0, 117.0], [2.0, 6.0], PortSide::Top),
        ],
        [
            GraphEdge::new(crossing, port(RUN), port(JUMP)),
            GraphEdge::new(clipped, port(ENTRY), port(EXIT)),
        ],
        [GraphGroup {
            id: LOCOMOTION,
            title: "Outside".into(),
            rect: Rect::new(145.0, 40.0, 30.0, 82.0),
            padding: 0.0,
            collapsed: false,
        }],
    )
    .unwrap();
    let mut host = AnimationHost::new(&snapshot);
    let mut graph = GraphController::new(snapshot, pane, GraphConfig::default()).unwrap();
    assert!(graph.set_view([90.0, 80.0], 1.0));
    assert_eq!(graph.hit_test([139.0, 111.0]), GraphHit::Canvas);
    assert_eq!(graph.hit_test([112.0, 94.0]), GraphHit::Edge(crossing));

    send(&mut graph, press([50.0, 38.0]), &StateMachine, &mut host);
    send(
        &mut graph,
        release([181.0, 125.0]),
        &StateMachine,
        &mut host,
    );
    assert_eq!(
        graph.selection().iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            GraphSelectId::Node(IDLE),
            GraphSelectId::Node(WALK),
            GraphSelectId::Node(RUN),
            GraphSelectId::Edge(crossing),
        ])
    );

    send(
        &mut graph,
        GraphInput::Press {
            pointer: MOUSE,
            button: PointerButton::Primary,
            position: [50.0, 38.0],
            modifiers: Modifiers::default(),
            space_held: false,
            selection_tool: SelectionTool::Lasso,
        },
        &StateMachine,
        &mut host,
    );
    for point in [
        [181.0, 38.0],
        [181.0, 125.0],
        [142.0, 125.0],
        [142.0, 65.0],
        [50.0, 65.0],
    ] {
        send(&mut graph, movement(point), &StateMachine, &mut host);
    }
    send(&mut graph, release([50.0, 38.0]), &StateMachine, &mut host);
    assert_eq!(
        graph.selection().iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([GraphSelectId::Node(IDLE), GraphSelectId::Node(WALK)])
    );
}

#[test]
fn large_world_node_has_positive_paint_bounds_and_a_precise_hit_box() {
    let x = 16_777_216.0;
    let snapshot =
        GraphSnapshot::new([GraphNode::new(IDLE, "", [x, 16.0], [1.0, 7.0])], [], []).unwrap();
    let mut graph = GraphController::new(
        snapshot,
        Rect::new(40.0, 30.0, 80.0, 60.0),
        GraphConfig::default(),
    )
    .unwrap();
    assert!(graph.set_view([f64::from(x) + 0.5, 20.0], 4.0));
    let paint = GraphPaint::default();
    let mut output = GraphRenderOutput::default();
    build_graph_scene(&graph, &paint, MaterialId(4), &mut output);
    assert!(output.draw_list().commands().iter().any(|command| {
        matches!(command, DrawCmd::SdfQuad { bounds, fill, .. }
            if *fill == paint.node && *bounds == Rect::new(78.0, 44.0, 4.0, 28.0))
    }));
    assert_eq!(graph.hit_test([81.5, 60.0]), GraphHit::NodeHeader(IDLE));
    assert_eq!(graph.hit_test([82.5, 60.0]), GraphHit::Canvas);
}

#[test]
fn captured_pan_applies_the_matching_release_position() {
    let (mut graph, mut host) = fixture();
    let before = graph.view().center();
    send(
        &mut graph,
        GraphInput::Press {
            pointer: MOUSE,
            button: PointerButton::Middle,
            position: [300.0, 30.0],
            modifiers: Modifiers::default(),
            space_held: false,
            selection_tool: SelectionTool::Marquee,
        },
        &StateMachine,
        &mut host,
    );
    send(
        &mut graph,
        movement([312.0, 41.0]),
        &StateMachine,
        &mut host,
    );
    assert!(
        !graph
            .handle_input(release([400.0, 40.0]), &StateMachine, &mut host)
            .unwrap()
    );
    assert_eq!(graph.view().center(), [before[0] - 12.0, before[1] - 11.0]);
    let middle_release = GraphInput::Release {
        pointer: MOUSE,
        button: PointerButton::Middle,
        position: [325.0, 64.0],
    };
    for input in [
        movement([400.0, 40.0]),
        middle_release.clone(),
        GraphInput::PointerCancel { pointer: MOUSE },
    ] {
        assert!(
            !graph
                .handle_input_for_device(InputDeviceId(17), input, &StateMachine, &mut host)
                .unwrap()
        );
        assert_eq!(graph.view().center(), [before[0] - 12.0, before[1] - 11.0]);
        assert_eq!(graph.view().captured_pointer(), Some(MOUSE));
    }
    send(&mut graph, middle_release, &StateMachine, &mut host);
    assert_eq!(graph.view().center(), [before[0] - 25.0, before[1] - 34.0]);
    assert!(graph.view().captured_pointer().is_none());
    assert!(host.phases.is_empty());
}

#[test]
fn group_drag_cancels_after_auto_pan_and_live_rejection() {
    let (mut graph, mut host) = fixture();
    let before = graph.snapshot().clone();
    let before_wire = *graph.geometry().wire(EdgeId(2)).unwrap();
    send(&mut graph, press([150.0, 157.0]), &StateMachine, &mut host);
    send(
        &mut graph,
        movement([832.0, 155.0]),
        &StateMachine,
        &mut host,
    );
    assert_eq!(graph.snapshot().group(LOCOMOTION).unwrap().rect.x, 842.0);
    assert!(
        graph
            .advance_auto_pan(0.5, &StateMachine, &mut host)
            .unwrap()
    );
    assert_eq!(graph.view().center(), [435.75, 210.0]);
    assert_eq!(graph.snapshot().group(LOCOMOTION).unwrap().rect.x, 857.75);
    assert_eq!(
        graph.snapshot().node(IDLE).unwrap().position,
        [857.75, 168.0]
    );
    send(
        &mut graph,
        GraphInput::Key {
            key: fret_core::KeyCode::Escape,
            modifiers: Modifiers::default(),
            pressed: true,
        },
        &StateMachine,
        &mut host,
    );
    assert_eq!(graph.snapshot(), &before);
    assert_eq!(graph.geometry().wire(EdgeId(2)), Some(&before_wire));
    assert_eq!(host.phases.last().unwrap().1, EditPhase::Cancel);
    let group = group_rect(before.group(LOCOMOTION).unwrap());
    let at = screen(&graph, [group.x + 6.0, group.y + 4.0]);
    send(&mut graph, press(at), &StateMachine, &mut host);
    send(
        &mut graph,
        movement([at[0] + 10.0, at[1]]),
        &StateMachine,
        &mut host,
    );
    host.reject_live = true;
    let rejected = graph.handle_input(movement([at[0] + 20.0, at[1]]), &StateMachine, &mut host);
    assert_eq!(rejected, Err("preview rejected"));
    assert_eq!(graph.snapshot(), &before);
    assert_eq!(host.phases.last().unwrap().1, EditPhase::Cancel);
    assert!(host.undo.is_empty());

    host.reject_live = false;
    send(&mut graph, press(at), &StateMachine, &mut host);
    send(
        &mut graph,
        release([at[0] + 20.0, at[1]]),
        &StateMachine,
        &mut host,
    );
    assert_eq!(host.undo.len(), 1);
    assert!(matches!(
        host.undo[0].edit,
        GraphEdit::MoveGroup {
            group: LOCOMOTION,
            ..
        }
    ));
    assert_eq!(host.layout, StateLayout::from_graph(graph.snapshot()));
}
