use fret_core::{
    EditPhase, InputDeviceId, KeyCode, Modifiers, NavDirection, PointerButton, PointerId, SeatId,
    TransactionSink,
};
use fret_graph::{
    ConnectionRejectReason, EdgeDraft, EdgeId, GraphConfig, GraphController, GraphEdge, GraphEdit,
    GraphGroup, GraphInput, GraphNode, GraphNodeId, GraphPoint, GraphSelectId, GraphSnapshot,
    GraphTransaction, GraphValidator, GroupId, PortDirection, PortId, PortRef, PortSide, PortSlot,
    PortSpec, ResizeHandle, ResizeTarget, SelectionTool, SnapConfig, geometry::world_to_screen,
};
use fret_render::Rect;

const A: GraphNodeId = GraphNodeId(1);
const B: GraphNodeId = GraphNodeId(2);
const C: GraphNodeId = GraphNodeId(3);
const D: GraphNodeId = GraphNodeId(4);
const SPLICE: GraphNodeId = GraphNodeId(5);
const IN: PortId = PortId(1);
const OUT: PortId = PortId(2);
const GROUP: GroupId = GroupId(1);
const PANE: Rect = Rect::new(0.0, 0.0, 400.0, 300.0);

struct Wires;

impl GraphValidator for Wires {
    fn can_connect(
        &self,
        _: &GraphSnapshot,
        draft: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        if draft.from.node == draft.to.node {
            return Err(ConnectionRejectReason::SelfLoop);
        }
        Ok(())
    }
}

struct NoWires;

impl GraphValidator for NoWires {
    fn can_connect(&self, _: &GraphSnapshot, _: EdgeDraft) -> Result<(), ConnectionRejectReason> {
        Err(ConnectionRejectReason::SelfLoop)
    }
}

#[derive(Default)]
struct Host {
    phases: Vec<GraphTransaction>,
    reject: Option<EditPhase>,
}

impl TransactionSink<GraphTransaction> for Host {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(&mut self, sample: GraphTransaction) -> Result<(), Self::Rejection> {
        let reject = self.reject == Some(sample.phase);
        self.phases.push(sample);
        if reject { Err("veto") } else { Ok(()) }
    }
}

fn graph(snapshot: GraphSnapshot, config: GraphConfig) -> GraphController {
    let mut graph = GraphController::new(snapshot, PANE, config).unwrap();
    assert!(graph.set_view([200.0, 150.0], 1.0));
    graph
}

fn card(id: GraphNodeId, position: GraphPoint) -> GraphNode {
    GraphNode::new(id, id.0.to_string(), position, [60.0, 40.0])
}

fn add_port(node: &mut GraphNode, side: PortSide) {
    let (key, direction) = match side {
        PortSide::Left => (IN, PortDirection::Input),
        PortSide::Right => (OUT, PortDirection::Output),
        _ => unreachable!(),
    };
    node.ports.push(PortSpec {
        key,
        label: "Signal".into(),
        direction,
        type_tag: "signal".into(),
        slot: PortSlot::Anchored {
            side,
            fraction: 0.5,
        },
    });
}

fn wiring(with_edges: bool) -> GraphController {
    let mut nodes = [
        card(A, [20.0, 40.0]),
        card(B, [270.0, 40.0]),
        card(C, [20.0, 150.0]),
        card(D, [270.0, 150.0]),
        card(SPLICE, [145.0, 235.0]),
    ];
    for index in [0, 2, 4] {
        add_port(&mut nodes[index], PortSide::Right);
    }
    for index in [1, 3, 4] {
        add_port(&mut nodes[index], PortSide::Left);
    }
    let edges = [
        GraphEdge::new(EdgeId(1), PortRef::new(A, OUT), PortRef::new(B, IN)),
        GraphEdge::new(EdgeId(2), PortRef::new(C, OUT), PortRef::new(D, IN)),
    ];
    graph(
        GraphSnapshot::new(nodes, edges.into_iter().filter(|_| with_edges), []).unwrap(),
        GraphConfig::default(),
    )
}

fn send(graph: &mut GraphController, host: &mut Host, input: GraphInput) {
    assert!(graph.handle_input(input, &Wires, host).unwrap());
}

fn key(key: KeyCode, shift: bool, pressed: bool) -> GraphInput {
    GraphInput::Key {
        key,
        modifiers: Modifiers {
            shift,
            ..Modifiers::default()
        },
        pressed,
    }
}

fn press(position: GraphPoint, selection_tool: SelectionTool) -> GraphInput {
    GraphInput::Press {
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        position,
        modifiers: Modifiers::default(),
        space_held: false,
        selection_tool,
    }
}

fn movement(position: GraphPoint) -> GraphInput {
    GraphInput::Move {
        pointer: PointerId::Mouse,
        position,
    }
}

fn release(position: GraphPoint) -> GraphInput {
    GraphInput::Release {
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        position,
    }
}

fn select(graph: &mut GraphController, host: &mut Host, position: GraphPoint) {
    send(graph, host, press(position, SelectionTool::Marquee));
    send(graph, host, release(position));
}

fn assert_phases(host: &Host, phases: &[EditPhase]) {
    assert_eq!(
        host.phases.iter().map(|tx| tx.phase).collect::<Vec<_>>(),
        phases
    );
    assert!(
        host.phases
            .iter()
            .all(|sample| sample.id == host.phases[0].id)
    );
}

#[test]
fn keyboard_cycles_nudges_and_submits_one_removal_with_incident_edges() {
    let mut graph = wiring(true);
    let mut host = Host::default();
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    assert!(graph.selection().contains(GraphSelectId::Node(A)));
    send(&mut graph, &mut host, key(KeyCode::Tab, true, true));
    assert!(graph.selection().contains(GraphSelectId::Node(SPLICE)));
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    let right = KeyCode::Arrow(NavDirection::Right);
    let down = KeyCode::Arrow(NavDirection::Down);
    for input in [
        key(right.clone(), false, true),
        key(right.clone(), true, true),
        key(down.clone(), true, true),
        key(right, false, false),
    ] {
        send(&mut graph, &mut host, input);
    }
    assert_eq!(graph.snapshot().node(A).unwrap().position, [31.0, 41.0]);
    assert_phases(
        &host,
        &[
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Live,
            EditPhase::Live,
        ],
    );
    send(&mut graph, &mut host, key(down, false, false));
    assert_eq!(host.phases.last().unwrap().phase, EditPhase::Commit);
    let f = KeyCode::Character("f".into());
    send(&mut graph, &mut host, key(f.clone(), false, true));
    assert_eq!(graph.view().center(), [61.0, 61.0]);
    let selected_zoom = graph.view().zoom();
    send(&mut graph, &mut host, key(f, true, true));
    assert!(graph.view().zoom() < selected_zoom);

    host.phases.clear();
    send(&mut graph, &mut host, key(KeyCode::Backspace, false, true));
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Commit]);
    assert_eq!(
        host.phases[1].edit,
        GraphEdit::RemoveSelection {
            nodes: vec![A],
            edges: vec![EdgeId(1)]
        }
    );
}

#[test]
fn another_keyboard_cannot_release_or_cancel_a_nudge_owner() {
    let mut graph = wiring(true);
    let mut host = Host::default();
    let owner = InputDeviceId(21);
    let other = InputDeviceId(22);
    let seat = SeatId(3);
    let right = KeyCode::Arrow(NavDirection::Right);
    let key = |key, pressed| GraphInput::Key {
        key,
        modifiers: Modifiers::default(),
        pressed,
    };
    let send = |graph: &mut GraphController, host: &mut Host, device, seat, input| {
        graph
            .handle_input_for_seat(device, seat, input, &Wires, host)
            .unwrap()
    };

    assert!(send(
        &mut graph,
        &mut host,
        owner,
        seat,
        key(KeyCode::Tab, true)
    ));
    assert!(send(
        &mut graph,
        &mut host,
        owner,
        seat,
        key(right.clone(), true)
    ));
    let position = graph.snapshot().node(A).unwrap().position;
    for (device, other_seat) in [(other, seat), (owner, SeatId(4))] {
        assert!(!send(
            &mut graph,
            &mut host,
            device,
            other_seat,
            key(right.clone(), false),
        ));
        assert!(!send(
            &mut graph,
            &mut host,
            device,
            other_seat,
            key(KeyCode::Escape, true),
        ));
        assert_eq!(graph.snapshot().node(A).unwrap().position, position);
        assert_eq!(host.phases.last().unwrap().phase, EditPhase::Live);
    }
    assert!(send(&mut graph, &mut host, owner, seat, key(right, false),));
    assert_eq!(host.phases.last().unwrap().phase, EditPhase::Commit);
    assert_eq!(graph.snapshot().node(A).unwrap().position, [30.0, 40.0]);
}

#[test]
fn deleting_a_retained_selection_ignores_hidden_items_but_removes_incident_edges() {
    let visible = wiring(true);
    let mut graph = graph(
        GraphSnapshot::new(
            visible.snapshot().nodes().cloned().map(|mut node| {
                if node.id != D && node.id != SPLICE {
                    node.group = Some(GROUP);
                }
                node
            }),
            visible.snapshot().edges().cloned(),
            [GraphGroup {
                id: GROUP,
                title: "Collapsible".into(),
                rect: Rect::new(10.0, 30.0, 330.0, 170.0),
                padding: 4.0,
                collapsed: false,
            }],
        )
        .unwrap(),
        GraphConfig::default(),
    );
    let mut host = Host::default();
    send(
        &mut graph,
        &mut host,
        press([5.0, 5.0], SelectionTool::Marquee),
    );
    send(&mut graph, &mut host, release([340.0, 205.0]));
    for item in [
        GraphSelectId::Node(A),
        GraphSelectId::Node(D),
        GraphSelectId::Edge(EdgeId(1)),
    ] {
        assert!(graph.selection().contains(item));
    }
    let hidden = GraphSnapshot::new(
        graph.snapshot().nodes().cloned(),
        graph.snapshot().edges().cloned(),
        [GraphGroup {
            collapsed: true,
            ..graph.snapshot().group(GROUP).unwrap().clone()
        }],
    )
    .unwrap();
    graph.replace_snapshot(hidden, &mut host).unwrap();
    send(&mut graph, &mut host, key(KeyCode::Delete, false, true));
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Commit]);
    assert_eq!(
        host.phases[1].edit,
        GraphEdit::RemoveSelection {
            nodes: vec![D],
            edges: vec![EdgeId(2)]
        }
    );
}

#[test]
fn another_seat_can_navigate_without_stealing_graph_cursor_or_cancelling_drag() {
    let mut graph = wiring(false);
    let mut host = Host::default();
    let seat = SeatId(2);
    let device = InputDeviceId(7);
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    send(
        &mut graph,
        &mut host,
        key(KeyCode::Character("]".into()), false, true),
    );
    for input in [
        key(KeyCode::Tab, true, true),
        key(KeyCode::Character("[".into()), false, true),
    ] {
        assert!(
            graph
                .handle_input_for_seat(device, seat, input, &Wires, &mut host)
                .unwrap()
        );
    }
    assert_eq!(graph.active_node_for_seat(SeatId::PRIMARY).unwrap().id, A);
    assert_eq!(graph.active_node_for_seat(seat).unwrap().id, SPLICE);
    assert_eq!(graph.focused_port(), Some(PortRef::new(A, OUT)));
    assert_eq!(
        graph.focused_port_for_seat(seat),
        Some(PortRef::new(SPLICE, IN))
    );

    let start = world_to_screen(graph.view(), [44.0, 56.0]);
    let end = [start[0] + 20.0, start[1]];
    send(&mut graph, &mut host, press(start, SelectionTool::Marquee));
    send(&mut graph, &mut host, movement(end));
    assert!(
        !graph
            .handle_input_for_seat(
                device,
                seat,
                key(KeyCode::Escape, false, true),
                &Wires,
                &mut host
            )
            .unwrap()
    );
    send(&mut graph, &mut host, release(end));
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert_eq!(graph.snapshot().node(A).unwrap().position, [40.0, 40.0]);
}

fn release_key(graph: &mut GraphController, host: &mut Host, button: KeyCode) {
    assert!(
        !graph
            .handle_input(key(button, false, false), &Wires, host)
            .unwrap()
    );
}

#[test]
fn keyboard_wiring_uses_the_same_preview_validation_and_transaction() {
    let mut graph = wiring(false);
    let mut host = Host::default();
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    send(&mut graph, &mut host, key(KeyCode::Enter, false, true));
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    let target = graph.connection_preview().unwrap().target.as_ref().unwrap();
    assert_eq!(target.port(), PortRef::new(B, IN));
    assert!(
        !graph
            .handle_input(key(KeyCode::Enter, false, true), &Wires, &mut host)
            .unwrap()
    );
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Live]);
    release_key(&mut graph, &mut host, KeyCode::Enter);
    send(&mut graph, &mut host, key(KeyCode::Enter, false, true));
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert!(
        matches!(&host.phases[2].edit, GraphEdit::Connect { candidate: Some(draft), .. }
        if draft.from == PortRef::new(A, OUT) && draft.to == PortRef::new(B, IN))
    );
    assert!(graph.connection_preview().is_none());

    host.phases.clear();
    release_key(&mut graph, &mut host, KeyCode::Enter);
    send(&mut graph, &mut host, key(KeyCode::Enter, false, true));
    send(&mut graph, &mut host, key(KeyCode::Escape, false, true));
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Cancel]);
}

#[test]
fn keyboard_wiring_accepts_numpad_enter_to_start_and_commit() {
    let mut graph = wiring(false);
    let mut host = Host::default();
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    send(
        &mut graph,
        &mut host,
        key(KeyCode::NumpadEnter, false, true),
    );
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    let target = graph.connection_preview().unwrap().target.as_ref().unwrap();
    assert_eq!(target.port(), PortRef::new(B, IN));
    assert!(
        !graph
            .handle_input(key(KeyCode::NumpadEnter, false, true), &Wires, &mut host)
            .unwrap()
    );
    release_key(&mut graph, &mut host, KeyCode::NumpadEnter);
    send(
        &mut graph,
        &mut host,
        key(KeyCode::NumpadEnter, false, true),
    );
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert!(
        matches!(&host.phases[2].edit, GraphEdit::Connect { candidate: Some(draft), .. }
        if draft.from == PortRef::new(A, OUT) && draft.to == PortRef::new(B, IN))
    );
    assert!(graph.connection_preview().is_none());
}

#[test]
fn keyboard_wiring_can_connect_a_bidirectional_port_to_itself() {
    struct SelfLoops;
    impl GraphValidator for SelfLoops {
        fn can_connect(
            &self,
            _: &GraphSnapshot,
            _: EdgeDraft,
        ) -> Result<(), ConnectionRejectReason> {
            Ok(())
        }
    }

    let mut node = card(A, [20.0, 40.0]);
    add_port(&mut node, PortSide::Right);
    node.ports[0].direction = PortDirection::Bidirectional;
    let snapshot = GraphSnapshot::new([node], [], []).unwrap();
    let mut graph = graph(snapshot, GraphConfig::default());
    let mut host = Host::default();
    for button in [KeyCode::Tab, KeyCode::Enter, KeyCode::Tab, KeyCode::Enter] {
        assert!(
            graph
                .handle_input(key(button.clone(), false, true), &SelfLoops, &mut host)
                .unwrap()
        );
        assert!(
            !graph
                .handle_input(key(button, false, false), &SelfLoops, &mut host)
                .unwrap()
        );
    }
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    let port = PortRef::new(A, OUT);
    assert!(matches!(
        &host.phases[2].edit,
        GraphEdit::Connect { candidate: Some(draft), .. } if draft.from == port && draft.to == port
    ));
}

#[test]
fn wire_and_splice_commits_recheck_the_current_graph_validator() {
    let mut graph = wiring(false);
    let mut host = Host::default();
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    send(&mut graph, &mut host, key(KeyCode::Enter, false, true));
    release_key(&mut graph, &mut host, KeyCode::Enter);
    send(&mut graph, &mut host, key(KeyCode::Tab, false, true));
    assert!(graph.connection_preview().unwrap().target.is_some());
    assert!(
        graph
            .handle_input(key(KeyCode::Enter, false, true), &NoWires, &mut host)
            .unwrap()
    );
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Cancel],
    );

    let mut graph = wiring(true);
    host.phases.clear();
    send(
        &mut graph,
        &mut host,
        press([160.0, 247.0], SelectionTool::Marquee),
    );
    send(&mut graph, &mut host, movement([160.0, 52.0]));
    assert_eq!(graph.splice_preview_edge(), Some(EdgeId(1)));
    assert!(
        graph
            .handle_input(release([160.0, 52.0]), &NoWires, &mut host)
            .unwrap()
    );
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert!(matches!(host.phases[2].edit, GraphEdit::MoveNodes { .. }));
}

#[test]
fn knife_commits_crossed_wires_once_and_reroute_is_placed_on_the_wire() {
    let mut graph = wiring(true);
    let mut host = Host::default();
    send(
        &mut graph,
        &mut host,
        press([160.0, 30.0], SelectionTool::Knife),
    );
    send(&mut graph, &mut host, movement([160.0, 190.0]));
    send(&mut graph, &mut host, movement([165.0, 35.0]));
    assert_eq!(graph.knife_path().len(), 3);
    send(&mut graph, &mut host, release([180.0, 190.0]));
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Commit]);
    assert_eq!(
        host.phases[1].edit,
        GraphEdit::DisconnectEdges(vec![EdgeId(1), EdgeId(2)])
    );
    assert!(graph.knife_path().is_empty());

    host.phases.clear();
    send(
        &mut graph,
        &mut host,
        GraphInput::InsertReroute {
            position: [150.0, 63.0],
        },
    );
    assert_phases(&host, &[EditPhase::Begin, EditPhase::Commit]);
    assert!(
        matches!(&host.phases[1].edit, GraphEdit::InsertReroute { edge: EdgeId(1), position }
        if (position[0] - 150.0).abs() < 0.01 && (position[1] - 60.0).abs() < 0.01)
    );
}

#[test]
fn drop_splices_in_one_commit_and_veto_restores_the_drag_baseline() {
    let mut graph = wiring(true);
    let mut host = Host {
        reject: Some(EditPhase::Commit),
        ..Host::default()
    };
    send(
        &mut graph,
        &mut host,
        press([160.0, 247.0], SelectionTool::Marquee),
    );
    send(&mut graph, &mut host, movement([160.0, 52.0]));
    assert_eq!(
        graph.handle_input(release([160.0, 52.0]), &Wires, &mut host),
        Err("veto")
    );
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert!(
        matches!(&host.phases[2].edit, GraphEdit::Batch(edits) if matches!(edits.as_slice(), [
            GraphEdit::MoveNodes { .. }, GraphEdit::SpliceNodeOnEdge { node: SPLICE, edge: EdgeId(1), in_port: IN, out_port: OUT }
        ]))
    );
    assert_eq!(
        graph.snapshot().node(SPLICE).unwrap().position,
        [145.0, 235.0]
    );
    assert!(graph.snapshot().edge(EdgeId(1)).is_some());
}

#[test]
fn drag_snaps_to_grid_and_prefers_the_closer_guide_on_its_axis() {
    let snapshot =
        GraphSnapshot::new([card(A, [21.0, 40.0]), card(B, [220.0, 105.0])], [], []).unwrap();
    let config = GraphConfig {
        snap: SnapConfig {
            grid_step: 10.0,
            snap_enabled: true,
            guide_tolerance: 4.0,
        },
        ..GraphConfig::default()
    };
    let mut graph = graph(snapshot, config);
    let mut host = Host::default();
    send(
        &mut graph,
        &mut host,
        press([35.0, 52.0], SelectionTool::Marquee),
    );
    send(&mut graph, &mut host, movement([121.0, 114.0]));
    assert_eq!(graph.snapshot().node(A).unwrap().position, [110.0, 105.0]);
    assert_eq!(
        graph.alignment_guides()[0].segment,
        [[110.0, 105.0], [280.0, 105.0]]
    );
    send(&mut graph, &mut host, release([121.0, 114.0]));
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert!(graph.alignment_guides().is_empty());
}

#[test]
fn node_and_group_grips_clamp_against_extents_and_cancel_or_commit() {
    let mut first = card(A, [70.0, 75.0]);
    first.group = Some(GROUP);
    let mut second = card(B, [180.0, 110.0]);
    second.group = Some(GROUP);
    let group = GraphGroup {
        id: GROUP,
        title: "Group".into(),
        rect: Rect::new(50.0, 50.0, 210.0, 150.0),
        padding: 10.0,
        collapsed: false,
    };
    let snapshot = GraphSnapshot::new([first, second], [], [group]).unwrap();
    let mut graph = graph(snapshot, GraphConfig::default());
    let mut host = Host::default();
    select(&mut graph, &mut host, [92.0, 90.0]);
    let grip = |graph: &GraphController, target, handle| {
        let rect = graph
            .resize_grips()
            .find(|grip| grip.target == target && grip.handle == handle)
            .unwrap()
            .rect;
        [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
    };
    let start = grip(&graph, ResizeTarget::Node(A), ResizeHandle::TopLeft);
    send(&mut graph, &mut host, press(start, SelectionTool::Marquee));
    send(&mut graph, &mut host, movement([10.0, 10.0]));
    assert_eq!(graph.snapshot().node(A).unwrap().position, [50.0, 50.0]);
    assert_eq!(graph.snapshot().node(A).unwrap().size, [80.0, 65.0]);
    send(&mut graph, &mut host, key(KeyCode::Escape, false, true));
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Cancel],
    );
    assert_eq!(graph.snapshot().node(A).unwrap().size, [60.0, 40.0]);

    host.phases.clear();
    let point = world_to_screen(graph.view(), [52.0, 53.0]);
    select(&mut graph, &mut host, point);
    let start = grip(&graph, ResizeTarget::Group(GROUP), ResizeHandle::Right);
    send(&mut graph, &mut host, press(start, SelectionTool::Marquee));
    send(&mut graph, &mut host, release([120.0, start[1]]));
    assert_phases(
        &host,
        &[EditPhase::Begin, EditPhase::Live, EditPhase::Commit],
    );
    assert_eq!(
        graph.snapshot().group(GROUP).unwrap().rect,
        Rect::new(50.0, 50.0, 190.0, 150.0)
    );
    assert!(matches!(
        &host.phases[2].edit,
        GraphEdit::ResizeGroup { group: GROUP, .. }
    ));
}

#[test]
fn cancelled_knife_and_unrelated_pointer_release_leave_the_document_untouched() {
    let mut graph = wiring(true);
    let mut host = Host::default();
    send(
        &mut graph,
        &mut host,
        press([160.0, 30.0], SelectionTool::Knife),
    );
    send(&mut graph, &mut host, movement([160.0, 190.0]));
    let other = GraphInput::Release {
        pointer: PointerId::Touch(11),
        button: PointerButton::Primary,
        position: [160.0, 190.0],
    };
    assert!(!graph.handle_input(other, &Wires, &mut host).unwrap());
    assert_eq!(graph.knife_path().len(), 2);
    send(&mut graph, &mut host, key(KeyCode::Escape, false, true));
    assert!(graph.knife_path().is_empty());
    assert!(host.phases.is_empty());
    assert_eq!(graph.snapshot().edges().len(), 2);
}

#[test]
fn resizing_updates_anchored_wires_and_restores_them_after_a_live_veto() {
    let mut graph = wiring(true);
    let mut host = Host::default();
    select(&mut graph, &mut host, [30.0, 52.0]);
    let original = *graph.geometry().wire(EdgeId(1)).unwrap();
    let right = graph
        .resize_grips()
        .find(|grip| grip.handle == ResizeHandle::Right)
        .unwrap();
    let center = [
        right.rect.x + right.rect.width / 2.0,
        right.rect.y + right.rect.height / 2.0,
    ];
    send(&mut graph, &mut host, press(center, SelectionTool::Marquee));
    send(
        &mut graph,
        &mut host,
        movement([center[0] + 20.0, center[1]]),
    );
    assert_eq!(
        graph.geometry().wire(EdgeId(1)).unwrap().cubic[0],
        [100.0, 60.0]
    );
    host.reject = Some(EditPhase::Live);
    assert_eq!(
        graph.handle_input(movement([center[0] + 40.0, center[1]]), &Wires, &mut host),
        Err("veto")
    );
    assert_phases(
        &host,
        &[
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Live,
            EditPhase::Cancel,
        ],
    );
    assert_eq!(*graph.geometry().wire(EdgeId(1)).unwrap(), original);
    assert_eq!(graph.snapshot().node(A).unwrap().size, [60.0, 40.0]);
}
