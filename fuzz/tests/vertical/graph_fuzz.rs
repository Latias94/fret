use fret_core::{
    EditPhase, InputDeviceId, KeyCode, Modifiers, NavDirection, PointerButton, PointerId,
    TransactionSink,
};
use fret_graph::{
    ConnectionRejectReason, EdgeDraft, EdgeId, GraphConfig, GraphController, GraphEdge, GraphGroup,
    GraphInput, GraphMinimap, GraphNode, GraphNodeId, GraphPaint, GraphPoint, GraphRenderOutput,
    GraphSnapshot, GraphTransaction, GraphValidator, GroupId, LayeredLayoutSolver, PortDirection,
    PortId, PortRef, PortSide, PortSlot, PortSpec, SelectionTool, build_graph_scene,
};
use fret_render::{MaterialId, Rect};

const IN_PORT: PortId = PortId(1);
const OUT_PORT: PortId = PortId(2);
const PANE: Rect = Rect::new(0.0, 0.0, 480.0, 320.0);

struct NoSelfLoopValidator;

impl GraphValidator for NoSelfLoopValidator {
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

#[derive(Default)]
struct FuzzHost {
    reject_next: Option<EditPhase>,
    tx_count: usize,
}

impl TransactionSink<GraphTransaction> for FuzzHost {
    type Receipt = ();
    type Rejection = &'static str;

    fn apply(&mut self, sample: GraphTransaction) -> Result<(), Self::Rejection> {
        self.tx_count += 1;
        if self.reject_next == Some(sample.phase) {
            return Err("veto");
        }
        Ok(())
    }
}

fn make_snapshot() -> GraphSnapshot {
    let mut nodes = Vec::new();
    for idx in 1..=6u64 {
        let id = GraphNodeId(idx);
        let col = ((idx - 1) % 3) as f32;
        let row = ((idx - 1) / 3) as f32;
        let mut node = GraphNode::new(
            id,
            format!("Node {idx}"),
            [40.0 + col * 140.0, 40.0 + row * 120.0],
            [80.0, 48.0],
        );
        node.ports.push(PortSpec {
            key: IN_PORT,
            label: "In".into(),
            direction: PortDirection::Input,
            type_tag: "f32".into(),
            slot: PortSlot::Anchored {
                side: PortSide::Left,
                fraction: 0.5,
            },
        });
        node.ports.push(PortSpec {
            key: OUT_PORT,
            label: "Out".into(),
            direction: PortDirection::Output,
            type_tag: "f32".into(),
            slot: PortSlot::Anchored {
                side: PortSide::Right,
                fraction: 0.5,
            },
        });
        nodes.push(node);
    }
    let edges = [
        GraphEdge::new(
            EdgeId(1),
            PortRef::new(GraphNodeId(1), OUT_PORT),
            PortRef::new(GraphNodeId(2), IN_PORT),
        ),
        GraphEdge::new(
            EdgeId(2),
            PortRef::new(GraphNodeId(2), OUT_PORT),
            PortRef::new(GraphNodeId(3), IN_PORT),
        ),
        GraphEdge::new(
            EdgeId(3),
            PortRef::new(GraphNodeId(4), OUT_PORT),
            PortRef::new(GraphNodeId(5), IN_PORT),
        ),
    ];
    let groups = [GraphGroup {
        id: GroupId(1),
        title: "Pipeline".into(),
        rect: Rect::new(20.0, 20.0, 400.0, 110.0),
        padding: 12.0,
        collapsed: false,
    }];
    GraphSnapshot::new(nodes, edges, groups).unwrap()
}

/// Fuzzes `fret-graph` across pan/zoom (including NaN/Inf rejection), marquee/lasso/knife
/// selection tools, node drags + cancel/veto rollback, keyboard & pointer wire connection,
/// multi-device isolation, `LayeredLayoutSolver`, `GraphMinimap`, and `build_graph_scene`.
pub(super) fn fuzz_graph(stream: &[u8]) {
    let mut graph = GraphController::new(make_snapshot(), PANE, GraphConfig::default()).unwrap();
    assert!(graph.set_view([220.0, 150.0], 1.0));
    // Verify non-finite view inputs are rejected cleanly.
    assert!(!graph.set_view([f64::NAN, 100.0], 1.0));
    assert!(!graph.set_view([100.0, 100.0], f64::NAN));
    assert!(!graph.set_view([100.0, 100.0], 0.0));

    let mut host = FuzzHost::default();
    let devices = [InputDeviceId::DEFAULT, InputDeviceId(1), InputDeviceId(2)];

    for chunk in stream.chunks(4).take(28) {
        let op = chunk[0] % 9;
        let a = chunk.get(1).copied().unwrap_or(0);
        let b = chunk.get(2).copied().unwrap_or(0);
        let c = chunk.get(3).copied().unwrap_or(0);
        let device = devices[usize::from(c) % devices.len()];
        host.reject_next = match c % 4 {
            1 => Some(EditPhase::Begin),
            2 => Some(EditPhase::Commit),
            _ => None,
        };

        let pt: GraphPoint = [f32::from(a) * 1.8, f32::from(b) * 1.2];
        let pt2: GraphPoint = [
            (pt[0] + f32::from(c as i8) * 0.8).clamp(0.0, 480.0),
            (pt[1] + f32::from(a as i8) * 0.6).clamp(0.0, 320.0),
        ];

        match op {
            0 => {
                // Pointer press -> drag -> release or PointerCancel across Marquee/Lasso/Knife.
                let tool = match a % 3 {
                    0 => SelectionTool::Marquee,
                    1 => SelectionTool::Lasso,
                    _ => SelectionTool::Knife,
                };
                let pointer = if b & 1 == 0 {
                    PointerId::Mouse
                } else {
                    PointerId::Touch(u64::from(b % 4) + 1)
                };
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Press {
                        pointer,
                        button: PointerButton::Primary,
                        position: pt,
                        modifiers: Modifiers {
                            shift: b & 2 != 0,
                            ..Modifiers::default()
                        },
                        space_held: b & 4 != 0,
                        selection_tool: tool,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Move {
                        pointer,
                        position: pt2,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
                if c & 1 == 0 {
                    let _ = graph.handle_input_for_device(
                        device,
                        GraphInput::Release {
                            pointer,
                            button: PointerButton::Primary,
                            position: pt2,
                        },
                        &NoSelfLoopValidator,
                        &mut host,
                    );
                } else {
                    let _ = graph.handle_input_for_device(
                        device,
                        GraphInput::PointerCancel { pointer },
                        &NoSelfLoopValidator,
                        &mut host,
                    );
                }
            }
            1 => {
                // Keyboard navigation, nudge, frame selection ('f'), or wiring (Enter/Escape).
                let key = match a % 8 {
                    0 => KeyCode::Tab,
                    1 => KeyCode::Enter,
                    2 => KeyCode::Escape,
                    3 => KeyCode::Arrow(NavDirection::Right),
                    4 => KeyCode::Arrow(NavDirection::Down),
                    5 => KeyCode::Arrow(NavDirection::Left),
                    6 => KeyCode::Arrow(NavDirection::Up),
                    _ => KeyCode::Character("f".into()),
                };
                let modifiers = Modifiers {
                    shift: b & 1 != 0,
                    ..Modifiers::default()
                };
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Key {
                        key: key.clone(),
                        modifiers,
                        pressed: true,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Key {
                        key,
                        modifiers,
                        pressed: false,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
            }
            2 => {
                // Pan/zoom viewport including extreme bounds and clamping checks.
                let zoom = match a % 5 {
                    0 => 0.01,
                    1 => 0.5,
                    2 => 1.0,
                    3 => 2.5,
                    _ => 20.0,
                };
                let center = [f64::from(b) * 2.0 - 128.0, f64::from(c) * 2.0 - 128.0];
                let _ = graph.set_view(center, zoom);
                let view = graph.view();
                assert!(view.zoom().is_finite() && view.zoom() > 0.0);
                assert!(view.center()[0].is_finite() && view.center()[1].is_finite());
            }
            3 => {
                // Reconnect an existing edge endpoint and cancel or commit.
                let edge = EdgeId(u64::from(a % 3) + 1);
                let end = if b & 1 == 0 {
                    fret_graph::EdgeEnd::From
                } else {
                    fret_graph::EdgeEnd::To
                };
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Reconnect {
                        pointer: PointerId::Mouse,
                        position: pt,
                        edge,
                        end,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Move {
                        pointer: PointerId::Mouse,
                        position: pt2,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Release {
                        pointer: PointerId::Mouse,
                        button: PointerButton::Primary,
                        position: pt2,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
            }
            4 => {
                // Insert reroute probe at arbitrary coordinates.
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::InsertReroute { position: pt },
                    &NoSelfLoopValidator,
                    &mut host,
                );
            }
            5 => {
                // Run LayeredLayoutSolver (valid & invalid NaN gap rejection).
                let solver = LayeredLayoutSolver {
                    origin: [f32::from(a), f32::from(b)],
                    layer_gap: f32::from(c % 64) + 8.0,
                    node_gap: f32::from(a % 32) + 4.0,
                };
                let solved = graph.solve_layout(&solver).expect("valid solver solves");
                assert_eq!(solved.len(), graph.snapshot().nodes().count());
                for placed in &solved {
                    assert!(
                        placed.bounds.x.is_finite()
                            && placed.bounds.y.is_finite()
                            && placed.bounds.width > 0.0
                            && placed.bounds.height > 0.0
                    );
                }
                let invalid_solver = LayeredLayoutSolver {
                    origin: [0.0, 0.0],
                    layer_gap: f32::NAN,
                    node_gap: 16.0,
                };
                assert!(graph.solve_layout(&invalid_solver).is_none());
            }
            6 => {
                // Resize viewport (valid & invalid rejection) and check minimap invariants.
                let w = f32::from(a).max(32.0) * 2.0;
                let h = f32::from(b).max(32.0) * 1.5;
                let _ = graph.set_viewport(Rect::new(0.0, 0.0, w, h));
                if let Some(minimap) = GraphMinimap::new(&graph, Rect::new(0.0, 0.0, 120.0, 80.0)) {
                    assert!(
                        minimap.viewport_rect.x.is_finite() && minimap.viewport_rect.y.is_finite()
                    );
                }
            }
            7 => {
                // Build render output & verify all projected label bounds stay finite.
                let mut output = GraphRenderOutput::default();
                build_graph_scene(&graph, &GraphPaint::default(), MaterialId(1), &mut output);
                for label in output.labels() {
                    assert!(
                        label.rect.x.is_finite()
                            && label.rect.y.is_finite()
                            && label.rect.width.is_finite()
                            && label.rect.height.is_finite()
                    );
                }
            }
            _ => {
                // Reset any active keyboard/pointer state via Escape.
                let _ = graph.handle_input_for_device(
                    device,
                    GraphInput::Key {
                        key: KeyCode::Escape,
                        modifiers: Modifiers::default(),
                        pressed: true,
                    },
                    &NoSelfLoopValidator,
                    &mut host,
                );
            }
        }
    }

    // Verify every surviving node retains finite coordinates after torture stream.
    for node in graph.snapshot().nodes() {
        assert!(node.position[0].is_finite() && node.position[1].is_finite());
        assert!(node.size[0].is_finite() && node.size[1].is_finite());
    }
}
