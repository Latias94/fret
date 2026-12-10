use std::{convert::Infallible, fs, path::Path, sync::Arc, time::Duration};

use fret_core::{
    ActionId, ActiveInputDevice, EditPhase, FocusMode, GestureCollector, GestureDelivery,
    GestureEvent, GestureId, GestureRegistration, GestureSpec, InputDeviceId, InputEvent,
    InputResponse, InputRoutePolicy as CoreRoutePolicy, KeyCode, KeyStroke, NodeId, NodeKind,
    OwnerStamp, PhysicalSequenceId, PointerButton, PointerDispatchOptions, PointerId,
    PointerSequenceKey, SeatId, SequencePhase, TransactionSink, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    input::{
        DragKindId, DragPayload, DropTarget, DropZones, PointerLockCursor, PointerPhase,
        arena::PointerSequence,
    },
};
use fret_data::{DataStore, PathId, UiBlueprint, UiValue};
use fret_game::{
    mount::{GAME_TAGS, GameHudMount},
    resource_bar::{ResourceBar, TrailDecay},
    stack::{ActivatableStack, InputRoutePolicy},
    touch::VirtualStick,
};
use fret_graph::{
    ConnectionPreview, ConnectionRejectReason, ConnectionTarget, EdgeDraft, EdgeEnd, EdgeId,
    GRAPH_CANVAS_TAG, GraphController, GraphEdge, GraphEdit, GraphHit, GraphInput, GraphMount,
    GraphNode, GraphNodeId, GraphPoint, GraphSnapshot, GraphTransaction, GraphValidator,
    PortDirection, PortId, PortRef, PortSide, PortSlot, PortSpec,
    geometry::{screen_to_world, world_to_screen},
};
use fret_render::Rect;
use fret_test::FretTester;

type PhysicalPointer = (InputDeviceId, PointerId);
const MOVE: PhysicalPointer = (InputDeviceId(11), PointerId::Touch(1));
const AIM: PhysicalPointer = (InputDeviceId(12), PointerId::Touch(2));
const MOUSE: PhysicalPointer = (InputDeviceId(13), PointerId::Mouse);
const PRIMARY: PointerButton = PointerButton::Primary;
const MOVING: [GraphPoint; 2] = [[0.75, 0.0], [0.0, -0.75]];
const CLICK: ActionId = ActionId(1);
const HUD: usize = 0;
const STUDIO: usize = 1;
const OUTPUT: PortRef = PortRef::new(GraphNodeId(1), PortId(1));
const INPUT: PortRef = PortRef::new(GraphNodeId(2), PortId(1));
const DRAFT: EdgeDraft = EdgeDraft {
    from: OUTPUT,
    to: INPUT,
    replacing: None,
};
const OUTPUT_ANCHOR: GraphPoint = [160.0, 96.0];
const INPUT_ANCHOR: GraphPoint = [352.0, 160.0];
const WIRE_MIDPOINT: GraphPoint = [256.0, 120.0];

const APP_MANIFEST: &[u8] = br#"
[package]
name = "play_in_editor"
version = "0.0.0"
role = "app"
entry = "src/play_in_editor.fret"

[dependencies]
"@fret_ui/game" = { path = "../fret-ui-game" }
"@fret_ui/studio" = { path = "../fret-ui-studio" }
"#;

const PLAY_IN_EDITOR: &[u8] = br#"@fret(1)
import { GameTokens } from "@fret_ui/game/tokens.fret"

import { PauseMenuShell } from "@fret_ui/game/components/pause_menu_shell.fret"

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

extern readonly pause_open: Bool = "editor.pause_open"

skin MeterFillSkin {
    size: .fill
    hit: .none
    a11y: .decorative
}

component HealthMeter() wraps headless::GameResourceBar {
    stack(w: 240px, h: 14px, hit: .none, bg: $GameTokens.track) {
        frame(skin: MeterFillSkin, bg: $GameTokens.signal.warning) as part ghost_trail
        frame(skin: MeterFillSkin, bg: $GameTokens.resource.health) as part current
        frame(skin: MeterFillSkin) as part preview
        frame(skin: MeterFillSkin) as part shield
    }
}

component GraphCanvasSkin() wraps headless::GraphCanvas {
    render_slot(size: .fill, bg: $StudioTokens.surface.viewport, hit: .opaque)
}

export component PlayInEditor() {
    row(w: 100vw, h: 100vh) {
        PauseMenuShell &hud(open: pause_open, host_width: 320px, host_height: .fill) {
            fill content {
                col(size: .fill, bg: $GameTokens.band) {
                    row {
                        frame &move(size: 160px, hit: .opaque)
                        frame &aim(size: 160px, hit: .opaque)
                    }
                    HealthMeter &health()
                }
            }
        }
        stack &studio(w: 1fr, h: .fill) {
            GraphCanvasSkin &graph()
            frame &studio_modal(size: .fill, hit: .opaque, bg: $StudioTokens.surface.overlay)
        }
    }
}
"#;

fn blueprint() -> UiBlueprint {
    let mut files = vec![
        ("app/fret.toml".into(), APP_MANIFEST.to_vec()),
        (
            "app/src/play_in_editor.fret".into(),
            PLAY_IN_EDITOR.to_vec(),
        ),
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registries");
    for package in ["fret-ui-game", "fret-ui-studio", "fret-ui-icons"] {
        collect_registry_files(&root, &root.join(package), &mut files);
    }
    files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    UiBlueprint::from_package_files("app", files).unwrap()
}

fn collect_registry_files(root: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            collect_registry_files(root, &path, files);
        } else {
            let package_path = path
                .strip_prefix(root)
                .unwrap()
                .iter()
                .map(|component| component.to_str().unwrap())
                .collect::<Vec<_>>()
                .join("/");
            files.push((package_path, fs::read(path).unwrap()));
        }
    }
}

fn graph(viewport: Rect) -> GraphController {
    let nodes = [
        (
            OUTPUT,
            "Output",
            [64.0, 64.0],
            PortDirection::Output,
            PortSide::Right,
        ),
        (
            INPUT,
            "Input",
            [352.0, 128.0],
            PortDirection::Input,
            PortSide::Left,
        ),
    ]
    .map(|(port, label, position, direction, side)| {
        let mut node = GraphNode::new(port.node, label, position, [96.0, 64.0]);
        node.ports.push(PortSpec {
            key: port.port,
            label: label.into(),
            direction,
            type_tag: "signal".into(),
            slot: PortSlot::Anchored {
                side,
                fraction: 0.5,
            },
        });
        node
    });
    let snapshot = GraphSnapshot::new(nodes, [], []).unwrap();
    let mut graph = GraphController::new(snapshot, viewport, Default::default()).unwrap();
    assert!(graph.set_view(
        [
            f64::from(viewport.width) / 2.0,
            f64::from(viewport.height) / 2.0
        ],
        1.0
    ));
    graph
}

#[derive(Debug)]
struct PortRules;

impl GraphValidator for PortRules {
    fn can_connect(
        &self,
        graph: &GraphSnapshot,
        draft: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason> {
        let from = graph.port(draft.from).unwrap();
        let to = graph.port(draft.to).unwrap();
        if from.direction != PortDirection::Output || to.direction != PortDirection::Input {
            return Err(ConnectionRejectReason::Direction);
        }
        if from.type_tag != to.type_tag {
            return Err(ConnectionRejectReason::TypeMismatch);
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct GraphHost {
    transactions: Vec<GraphTransaction>,
    edges: Vec<GraphEdge>,
}

impl TransactionSink<GraphTransaction> for GraphHost {
    type Receipt = ();
    type Rejection = Infallible;

    fn apply(&mut self, tx: GraphTransaction) -> Result<(), Infallible> {
        if tx.phase == EditPhase::Commit {
            let GraphEdit::Connect {
                candidate: Some(draft),
                original: None,
                ..
            } = tx.edit
            else {
                panic!("expected a new connection: {tx:?}");
            };
            self.edges.push(GraphEdge::new(
                EdgeId(self.edges.len() as u64 + 1),
                draft.from,
                draft.to,
            ));
        }
        self.transactions.push(tx);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct GestureCursor {
    id: GestureId,
    previous: Option<(GestureEvent, GraphPoint)>,
}

fn register_graph_drag(press: &mut GestureCollector<'_>, owner: OwnerStamp, depth: usize) {
    press
        .register(GestureRegistration {
            owner,
            spec: GestureSpec::FreeDrag { slop: 0.0 },
            depth,
            immediate: true,
            strict_tap: false,
        })
        .unwrap();
}

impl GestureCursor {
    // Core exposes the last winning sample and retains the sequence's terminal phase.
    fn read(&mut self, tree: &UiTree) -> Option<(PointerSequence, GestureEvent)> {
        let arena = tree.gesture_arena();
        let seq = *arena.sequence(self.id).unwrap();
        let mut sample = arena.last_sample(self.id).unwrap();
        sample.delivery = match seq.phase {
            SequencePhase::Won => {
                let stamp = (sample, seq.last);
                if self.previous.replace(stamp) == Some(stamp) {
                    return None;
                }
                sample.delivery
            }
            SequencePhase::Ended => GestureDelivery::End,
            SequencePhase::Cancelled => GestureDelivery::Cancel,
            phase => panic!("expected a claimed or retired gesture, got {phase:?}"),
        };
        Some((seq, sample))
    }
}

struct PlayInEditor {
    ui: FretTester,
    owners: [NodeId; 3],
    panes: [NodeId; 2],
    pause_open: PathId,
    studio_modal: NodeId,
    stacks: [ActivatableStack; 2],
    _mount_lifetime: Arc<()>,
    hud_meter: GameHudMount,
    graph_mount: GraphMount,
    graph: GraphController,
    host: GraphHost,
    sticks: [VirtualStick; 2],
    gestures: [Option<GestureCursor>; 3],
}

impl PlayInEditor {
    fn new() -> Self {
        let tags = GAME_TAGS
            .iter()
            .copied()
            .chain([GRAPH_CANVAS_TAG])
            .collect::<Vec<_>>();
        let mut store = DataStore::new();
        let path = store.path("editor.graph");
        assert!(store.set(path, UiValue::Object(Default::default())));
        let pause_open = store.path("editor.pause_open");
        assert!(store.set(pause_open, false.into()));
        let mut ui =
            FretTester::mount_with_store(blueprint(), "PlayInEditor", (960.0, 320.0), &tags, store)
                .unwrap();
        let panes = ["hud", "studio"].map(|name| node(&ui, name));
        let owners = ["move", "aim", "graph"].map(|key| node(&ui, key));
        let studio_modal = node(&ui, "studio_modal");
        assert_eq!(ui.tree.parent(panes[0]), ui.tree.parent(panes[1]));
        assert_eq!(ui.tree.parent(owners[2]), Some(panes[1]));
        let mount_lifetime = Arc::new(());
        let stacks = panes.map(|pane| {
            ui.tree
                .set_mount_interaction_limits(pane, Arc::downgrade(&mount_lifetime), 1, 0)
                .unwrap();
            ActivatableStack::new(&mut ui.tree, pane, InputRoutePolicy::GAME_AND_UI).unwrap()
        });
        ui.tree.park_layer(studio_modal).unwrap();
        for owner in owners {
            ui.tree.set_click_action(owner, Some(CLICK));
        }
        let meter = node(&ui, "health");
        let (hud_meter, graph_mount) = ui
            .with_mount(|tree, store, _, mount| {
                (
                    GameHudMount::attach(tree, store, mount, meter).unwrap(),
                    GraphMount::bind(tree, store, mount, owners[2], path).unwrap(),
                )
            })
            .unwrap();
        assert!(ui.pump(Duration::ZERO).unwrap().stats.layout_passes > 0);
        let graph = graph(ui.tree.bounds(owners[2]).unwrap());
        Self {
            ui,
            owners,
            panes,
            pause_open,
            studio_modal,
            stacks,
            _mount_lifetime: mount_lifetime,
            hud_meter,
            graph_mount,
            graph,
            host: GraphHost::default(),
            sticks: [(); 2].map(|_| VirtualStick::new(32.0, 0.0, 0.75).unwrap()),
            gestures: [None; 3],
        }
    }

    fn dispatch(&mut self, device: InputDeviceId, event: InputEvent) -> Option<NodeId> {
        self.dispatch_with_sequence(device, event, None).target
    }

    fn focus_graph(&mut self) {
        let canvas = self.owners[2];
        let root = self.ui.root();
        self.ui
            .tree
            .set_control_focus_mode(canvas, Some(FocusMode::All));
        assert!(self.ui.tree.set_focus_in(root, canvas));
    }

    fn dispatch_with_sequence(
        &mut self,
        device: InputDeviceId,
        event: InputEvent,
        sequence: Option<PointerSequenceKey>,
    ) -> InputResponse {
        let root = self.ui.root();
        let mut collect = |press: &mut GestureCollector<'_>| {
            let node = press.target();
            let Some(index) = self.owners.iter().position(|&owner| owner == node) else {
                return;
            };
            let owner = OwnerStamp {
                node,
                occupant: press.tree().occupant_epoch(node).unwrap(),
                registration_gen: 0,
            };
            let depth = std::iter::successors(press.tree().parent(node), |&parent| {
                press.tree().parent(parent)
            })
            .count();
            if let Some(stick) = self.sticks.get_mut(index) {
                if stick.register_candidate(press, owner, depth).is_err() {
                    return;
                }
            } else {
                register_graph_drag(press, owner, depth);
            }
            assert!(
                self.gestures[index]
                    .replace(GestureCursor {
                        id: press.gesture(),
                        previous: None
                    })
                    .is_none()
            );
        };
        let options = PointerDispatchOptions {
            device: Some(device),
            collect_gestures: Some(&mut collect),
        };
        let response = if let Some(sequence) = sequence {
            self.ui.tree.dispatch_with_pointer_sequence(
                root,
                event,
                Default::default(),
                options,
                sequence,
            )
        } else {
            self.ui
                .tree
                .dispatch_with_pointer_options(root, event, Default::default(), options)
        };
        self.deliver_gestures();
        assert_eq!(self.ui.tree.pending_actions(), [], "a drag leaked a click");
        response
    }

    fn deliver_gestures(&mut self) {
        for index in 0..self.owners.len() {
            let Some((seq, sample)) = self.gestures[index]
                .as_mut()
                .and_then(|cursor| cursor.read(&self.ui.tree))
            else {
                continue;
            };
            assert_eq!(sample.owner.node, self.owners[index]);
            assert_eq!(seq.seat, SeatId::PRIMARY);
            assert_eq!(seq.surface, self.ui.root());
            assert!(seq.click_suppressed);
            if matches!(
                sample.delivery,
                GestureDelivery::End | GestureDelivery::Cancel
            ) {
                self.gestures[index] = None;
            }
            if let Some(stick) = self.sticks.get_mut(index) {
                let position = self
                    .ui
                    .tree
                    .layout_point(sample.owner.node, seq.last)
                    .unwrap();
                assert!(stick.handle_gesture(seq.key.pointer, sample, position));
            } else {
                assert!(
                    self.route_graph(seq, sample),
                    "graph rejected its routed gesture {sample:?}"
                );
            }
        }
    }

    fn route_graph(&mut self, seq: PointerSequence, sample: GestureEvent) -> bool {
        let pointer = seq.key.pointer;
        let button = seq.key.button;
        let position = seq.last;
        let input = match sample.delivery {
            GestureDelivery::Begin { .. } => {
                let capture = self
                    .ui
                    .tree
                    .pointer_capture_for_device(seq.key.device, pointer)
                    .unwrap();
                assert!(self.ui.tree.capture_gesture_edit_pointer(
                    sample.gesture,
                    sample.candidate,
                    capture,
                    PointerLockCursor::Visible
                ));
                GraphInput::Press {
                    pointer,
                    button,
                    position: seq.down,
                    modifiers: Default::default(),
                    space_held: false,
                    selection_tool: Default::default(),
                }
            }
            GestureDelivery::Update { .. } => GraphInput::Move { pointer, position },
            GestureDelivery::End => GraphInput::Release {
                pointer,
                button,
                position,
            },
            GestureDelivery::Cancel => GraphInput::PointerCancel { pointer },
            GestureDelivery::SuppressClick => unreachable!(),
        };
        let routed = self
            .graph
            .handle_input_for_device(seq.key.device, input, &PortRules, &mut self.host)
            .unwrap();
        if routed {
            self.publish_graph();
        }
        routed
    }

    fn publish_graph(&mut self) {
        let published = self
            .ui
            .with_mount(|tree, store, _, mount| {
                self.graph_mount.publish(&self.graph, tree, store, mount)
            })
            .unwrap();
        assert!(published);
    }

    fn apply_host_edges(&mut self) {
        let graph = self.graph.snapshot();
        let snapshot = GraphSnapshot::new(
            graph.nodes().cloned(),
            self.host.edges.clone(),
            graph.groups().cloned(),
        )
        .unwrap();
        self.graph
            .replace_snapshot(snapshot, &mut self.host)
            .unwrap();
        self.publish_graph();
        self.ui
            .pump_with_mount_deltas(Duration::ZERO, |tree, _, mount, delta| {
                self.graph_mount
                    .sync(&mut self.graph, tree, mount, delta, &mut self.host)
                    .unwrap();
            })
            .unwrap();
    }

    fn pointer(
        &mut self,
        (device, pointer): PhysicalPointer,
        phase: PointerPhase,
        at: GraphPoint,
    ) -> Option<NodeId> {
        self.dispatch(device, phase.at(pointer, at))
    }

    fn cancel(&mut self, (device, id): PhysicalPointer) {
        self.dispatch(device, InputEvent::PointerCancel { id });
    }

    fn motion(&mut self, pointer: PhysicalPointer, at: GraphPoint) {
        let delta = self
            .ui
            .tree
            .pointer_gesture_for_device(self.ui.root(), pointer.0, pointer.1, PRIMARY)
            .and_then(|id| self.ui.tree.gesture_arena().sequence(id))
            .map_or([0.0; 2], |seq| [at[0] - seq.last[0], at[1] - seq.last[1]]);
        self.pointer(pointer, PointerPhase::Move(delta), at);
    }

    fn stick_origins(&self) -> [GraphPoint; 2] {
        [self.owners[0], self.owners[1]].map(|owner| {
            let bounds = self.ui.tree.bounds(owner).unwrap();
            [
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            ]
        })
    }

    fn screen(&self, point: GraphPoint) -> GraphPoint {
        world_to_screen(self.graph.view(), point)
    }

    fn preview(&self) -> &ConnectionPreview {
        self.graph
            .connection_preview()
            .expect("active wire preview")
    }

    fn begin_drags(&mut self) {
        let [left, right] = self.stick_origins();
        let output = self.screen(OUTPUT_ANCHOR);
        assert_eq!(self.graph.hit_test(output), GraphHit::Port(OUTPUT));
        for (index, (pointer, at)) in [(MOVE, left), (AIM, right), (MOUSE, output)]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                self.pointer(pointer, PointerPhase::Down(PRIMARY), at),
                Some(self.owners[index])
            );
        }
        self.assert_sticks([[0.0; 2]; 2]);
        let from_press = self.preview().clone();
        assert_eq!(from_press.cubic[3], OUTPUT_ANCHOR);

        self.motion(MOVE, [left[0] + 24.0, left[1]]);
        self.assert_sticks([[0.75, 0.0], [0.0; 2]]);
        assert_eq!(self.preview(), &from_press);
        self.motion(MOUSE, self.screen(WIRE_MIDPOINT));
        self.assert_sticks([[0.75, 0.0], [0.0; 2]]);
        let preview = self.preview().clone();
        assert_eq!(preview.cubic[3], WIRE_MIDPOINT);
        assert_eq!(preview.target, None);
        self.motion(AIM, [right[0], right[1] - 24.0]);
        self.assert_sticks(MOVING);
        assert_eq!(self.preview(), &preview);
        assert!(self.sticks.iter().all(VirtualStick::sprinting));
        assert!(self.host.edges.is_empty());
    }

    fn assert_sticks(&self, expected: [GraphPoint; 2]) {
        assert_eq!(self.sticks.each_ref().map(VirtualStick::movement), expected);
        let pointers = self.sticks.each_ref().map(VirtualStick::active_pointer);
        assert_eq!(pointers, [Some(MOVE.1), Some(AIM.1)]);
    }

    fn assert_drag_captures(&self) {
        let tree = &self.ui.tree;
        for ((device, pointer), owner) in [MOVE, AIM, MOUSE].into_iter().zip(self.owners) {
            let capture = tree.pointer_capture_for_device(device, pointer).unwrap();
            assert_eq!(capture.target, owner);
        }
    }

    fn open_modal(&mut self, pane: usize) {
        let root = self.ui.root();
        let modal = if pane == HUD {
            assert!(self.ui.store.set(self.pause_open, true.into()));
            self.ui.pump(Duration::ZERO).unwrap();
            let scrim = child_part(&self.ui, self.panes[HUD], "scrim");
            assert!(
                self.ui.tree.close_layer(scrim),
                "PauseMenuShell must have opened its scrim"
            );
            scrim
        } else {
            self.studio_modal
        };
        let layer =
            Layer::new(modal, LayerKind::Modal).with(|layer| layer.anchor = Some(self.panes[pane]));
        self.ui.tree.open_layer(root, layer).unwrap();
        self.stacks[pane]
            .push(&mut self.ui.tree, layer.root, InputRoutePolicy::UI_ONLY)
            .unwrap();
        self.deliver_gestures();
        assert_eq!(self.stacks[pane].active_node(), layer.root);
        assert_eq!(
            self.ui.tree.input_route_policy(root, layer.root),
            CoreRoutePolicy::UiOnly
        );
        assert_eq!(
            self.ui.tree.input_route_policy(root, self.panes[1 - pane]),
            CoreRoutePolicy::UiThenEngine
        );
        assert!(self.ui.tree.pending_actions().is_empty());
    }

    fn close_modal(&mut self, pane: usize) {
        let modal = self.stacks[pane].active_node();
        assert!(self.ui.tree.close_layer(modal));
        if pane == HUD {
            assert!(self.ui.store.set(self.pause_open, false.into()));
            self.ui.pump(Duration::ZERO).unwrap();
        }
        self.stacks[pane].refresh(&mut self.ui.tree).unwrap();
        assert_eq!(
            self.stacks[pane].input_route_policy(),
            InputRoutePolicy::GAME_AND_UI
        );
    }
}

fn node(ui: &FretTester, handle: &str) -> NodeId {
    ui.mounted()
        .unwrap()
        .named_node(handle)
        .unwrap_or_else(|| panic!("missing handle &{handle}"))
}

fn child_part(ui: &FretTester, parent: NodeId, part: &str) -> NodeId {
    let mounted = ui.mounted().unwrap();
    ui.tree
        .children(parent)
        .iter()
        .copied()
        .find(|&node| mounted.part(node) == Some(part))
        .unwrap_or_else(|| panic!("missing child part {part}"))
}

fn assert_transaction(samples: &[GraphTransaction], terminal: EditPhase) {
    let [begin, live, end] = samples else {
        panic!("expected one transaction, got {samples:?}")
    };
    assert_eq!([live.id, end.id], [begin.id; 2]);
    assert_eq!(
        [begin.phase, live.phase, end.phase],
        [EditPhase::Begin, EditPhase::Live, terminal],
    );
    for (sample, candidate) in samples.iter().zip([
        None,
        Some(DRAFT),
        (terminal == EditPhase::Commit).then_some(DRAFT),
    ]) {
        assert_eq!(
            sample.edit,
            GraphEdit::Connect {
                fixed: OUTPUT,
                free_end: EdgeEnd::To,
                original: None,
                candidate,
            }
        );
    }
}

#[test]
fn mounted_wire_drag_ignores_other_mouse_updates_and_terminals() {
    let mut play = PlayInEditor::new();
    let canvas = play.owners[2];
    let root = play.ui.root();
    let other_device = InputDeviceId(14);
    let pointer = PointerId::Mouse;
    let output = play.screen(OUTPUT_ANCHOR);
    let input = play.screen(INPUT_ANCHOR);
    let delta = [input[0] - output[0], input[1] - output[1]];
    let owner = OwnerStamp {
        node: canvas,
        occupant: play.ui.tree.occupant_epoch(canvas).unwrap(),
        registration_gen: 0,
    };
    let depth = std::iter::successors(play.ui.tree.parent(canvas), |&parent| {
        play.ui.tree.parent(parent)
    })
    .count();
    let mut other_gesture = None;
    // Deliver both mice's arena samples to the mounted canvas while the first owns the draft.
    let mut dispatch_other = |play: &mut PlayInEditor, event| {
        let mut collect = |press: &mut GestureCollector<'_>| {
            assert_eq!(press.target(), canvas);
            register_graph_drag(press, owner, depth);
            other_gesture = Some(GestureCursor {
                id: press.gesture(),
                previous: None,
            });
        };
        let _ = play.ui.tree.dispatch_with_pointer_options(
            root,
            event,
            Default::default(),
            PointerDispatchOptions {
                device: Some(other_device),
                collect_gestures: Some(&mut collect),
            },
        );
        let (seq, sample) = other_gesture
            .as_mut()
            .unwrap()
            .read(&play.ui.tree)
            .expect("the second mouse delivered a sample");
        assert_eq!((seq.key.device, seq.key.pointer), (other_device, pointer));
        assert_eq!(sample.owner.node, canvas);
        assert!(!play.route_graph(seq, sample), "foreign sample {sample:?}");
        assert!(play.ui.tree.pending_actions().is_empty());
        sample.delivery
    };

    for terminal in [EditPhase::Cancel, EditPhase::Commit] {
        let start = play.host.transactions.len();
        assert_eq!(
            play.pointer(MOUSE, PointerPhase::Down(PRIMARY), output),
            Some(canvas)
        );
        play.motion(MOUSE, play.screen(WIRE_MIDPOINT));
        let preview = play.preview().clone();
        assert_eq!(preview.cubic[3], WIRE_MIDPOINT);
        assert_eq!(preview.target, None);

        assert!(matches!(
            dispatch_other(&mut play, PointerPhase::Down(PRIMARY).at(pointer, output)),
            GestureDelivery::Begin { .. }
        ));
        assert!(matches!(
            dispatch_other(&mut play, PointerPhase::Move(delta).at(pointer, input)),
            GestureDelivery::Update { .. }
        ));
        assert_eq!(play.preview(), &preview);
        assert_eq!(play.host.transactions.len(), start + 1);

        play.motion(MOUSE, input);
        let snapped = play.preview().clone();
        assert_eq!(
            snapped.target,
            Some(ConnectionTarget::Valid {
                port: INPUT,
                draft: DRAFT,
            })
        );

        let (event, delivery) = if terminal == EditPhase::Cancel {
            (
                InputEvent::PointerCancel { id: pointer },
                GestureDelivery::Cancel,
            )
        } else {
            (
                PointerPhase::Up(PRIMARY).at(pointer, input),
                GestureDelivery::End,
            )
        };
        assert_eq!(dispatch_other(&mut play, event), delivery);
        assert_eq!(play.preview(), &snapped);
        assert_eq!(play.host.transactions.len(), start + 2);
        assert!(play.host.edges.is_empty());

        if terminal == EditPhase::Cancel {
            play.cancel(MOUSE);
            assert!(play.host.edges.is_empty());
        } else {
            play.pointer(MOUSE, PointerPhase::Up(PRIMARY), input);
            let [edge] = play.host.edges.as_slice() else {
                panic!("expected one committed edge")
            };
            assert_eq!((edge.from(), edge.to()), (OUTPUT, INPUT));
        }
        assert!(play.graph.connection_preview().is_none());
        assert_transaction(&play.host.transactions[start..], terminal);
    }
}

#[test]
fn hud_modal_cancels_both_sticks_and_the_sibling_graph_commits_once() {
    let mut play = PlayInEditor::new();
    let [left, right] = play.stick_origins();
    let root = play.ui.root();
    // A plain tap proves the click probe is armed on the same targets used by the sticks.
    for ((device, pointer), at) in [(MOVE, left), (AIM, right)] {
        for phase in [PointerPhase::Down(PRIMARY), PointerPhase::Up(PRIMARY)] {
            let _ = play.ui.tree.dispatch_with_pointer_options(
                root,
                phase.at(pointer, at),
                Default::default(),
                PointerDispatchOptions {
                    device: Some(device),
                    ..Default::default()
                },
            );
        }
    }
    let clicks = play
        .ui
        .tree
        .drain_actions()
        .map(|action| match action {
            UiAction::Trigger {
                source,
                action: CLICK,
                ..
            } => source,
            other => panic!("expected a probe click, got {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(clicks, play.owners[..2]);

    play.begin_drags();
    let preview = play.preview().clone();
    let input = play.screen(INPUT_ANCHOR);
    // Keep the captured graph drag even when the mouse crosses into the HUD.
    play.motion(MOUSE, left);
    assert_eq!(
        play.preview().cubic[3],
        screen_to_world(play.graph.view(), left)
    );
    play.assert_sticks(MOVING);
    play.motion(MOUSE, play.screen(WIRE_MIDPOINT));
    assert_eq!(play.preview(), &preview);
    for (owner, at) in [(MOVE, left), (AIM, right), (MOUSE, input)] {
        for (device, id) in [
            (InputDeviceId(99), owner.1),
            (owner.0, PointerId::Touch(99)),
        ] {
            for event in [
                PointerPhase::Up(PRIMARY).at(id, at),
                InputEvent::PointerCancel { id },
            ] {
                play.dispatch(device, event);
                play.assert_drag_captures();
                play.assert_sticks(MOVING);
                assert_eq!(play.preview(), &preview);
            }
        }
    }

    play.open_modal(HUD);
    for (stick, (device, pointer)) in play.sticks.iter().zip([MOVE, AIM]) {
        assert_eq!(stick.active_pointer(), None);
        assert_eq!(stick.movement(), [0.0; 2]);
        assert!(!stick.sprinting());
        assert!(
            play.ui
                .tree
                .pointer_capture_for_device(device, pointer)
                .is_none()
        );
    }
    assert!(!play.ui.tree.modal_allows(root, play.owners[0]));
    assert!(!play.ui.tree.modal_allows(root, play.owners[1]));
    assert!(play.ui.tree.modal_allows(root, play.owners[2]));
    assert_eq!(play.preview(), &preview);
    play.pointer(MOVE, PointerPhase::Up(PRIMARY), left);
    play.motion(MOUSE, input);
    let snapped = play.preview();
    assert_eq!(
        snapped.target,
        Some(ConnectionTarget::Valid {
            port: INPUT,
            draft: DRAFT
        })
    );
    assert_eq!(snapped.cubic[3], INPUT_ANCHOR);
    assert!(play.host.edges.is_empty());
    play.pointer(MOUSE, PointerPhase::Up(PRIMARY), input);
    assert!(play.graph.connection_preview().is_none());
    assert_transaction(&play.host.transactions, EditPhase::Commit);
    let [edge] = play.host.edges.as_slice() else {
        panic!("expected one committed edge")
    };
    assert_eq!((edge.from(), edge.to()), (OUTPUT, INPUT));

    play.close_modal(HUD);
    play.motion(AIM, right);
    play.pointer(AIM, PointerPhase::Up(PRIMARY), right);
    assert_eq!(
        play.sticks.each_ref().map(VirtualStick::movement),
        [[0.0; 2]; 2]
    );
}

#[test]
fn studio_modal_and_mouse_cancel_leave_both_sticks_live() {
    let mut play = PlayInEditor::new();
    play.begin_drags();
    let input = play.screen(INPUT_ANCHOR);
    play.motion(MOUSE, input);
    let root = play.ui.root();
    play.open_modal(STUDIO);
    assert!(!play.ui.tree.modal_allows(root, play.owners[2]));
    for owner in &play.owners[..2] {
        assert!(play.ui.tree.modal_allows(root, *owner));
    }
    assert!(play.graph.connection_preview().is_none());
    assert!(
        play.ui
            .tree
            .pointer_capture_for_device(MOUSE.0, MOUSE.1)
            .is_none()
    );
    play.assert_sticks(MOVING);
    let [left, right] = play.stick_origins();
    play.motion(MOVE, [left[0] - 16.0, left[1]]);
    play.assert_sticks([[-0.5, 0.0], [0.0, -0.75]]);
    play.motion(AIM, [right[0], right[1] + 16.0]);
    play.assert_sticks([[-0.5, 0.0], [0.0, 0.5]]);
    assert_transaction(&play.host.transactions, EditPhase::Cancel);
    play.close_modal(STUDIO);
    play.pointer(MOUSE, PointerPhase::Up(PRIMARY), input);

    let output = play.screen(OUTPUT_ANCHOR);
    play.pointer(MOUSE, PointerPhase::Down(PRIMARY), output);
    play.motion(MOUSE, input);
    play.cancel(MOUSE);
    assert!(play.graph.connection_preview().is_none());
    play.pointer(MOUSE, PointerPhase::Up(PRIMARY), input);
    let (modal_drag, mouse_drag) = play.host.transactions.split_at(3);
    assert_ne!(modal_drag[0].id, mouse_drag[0].id);
    assert_transaction(mouse_drag, EditPhase::Cancel);
    assert!(play.host.edges.is_empty());
    assert_eq!(play.graph.snapshot().edges().count(), 0);
    play.assert_sticks([[-0.5, 0.0], [0.0, 0.5]]);
    play.motion(MOVE, [left[0], left[1] - 8.0]);
    play.assert_sticks([[0.0, -0.25], [0.0, 0.5]]);
    play.motion(AIM, [right[0] + 8.0, right[1]]);
    play.assert_sticks([[0.0, -0.25], [0.25, 0.0]]);
}

#[test]
fn wire_preview_survives_finite_inverse_overflow_and_recovers_on_the_canvas() {
    let mut play = PlayInEditor::new();
    assert!(play.graph.set_view(play.graph.view().center(), 0.5));
    play.begin_drags();

    for x in [f32::MAX, f32::MIN] {
        play.motion(MOUSE, [x, 0.0]);
        let preview = play.preview();
        assert!(
            preview
                .cubic
                .iter()
                .flatten()
                .all(|value| value.is_finite())
        );
        assert_eq!(preview.cubic[0], OUTPUT_ANCHOR);
        assert_eq!(preview.cubic[3][0], x);
        assert_eq!(preview.target, None);

        let last = preview.clone();
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                !play
                    .graph
                    .handle_input_for_device(
                        MOUSE.0,
                        GraphInput::Move {
                            pointer: MOUSE.1,
                            position: [invalid, 0.0]
                        },
                        &PortRules,
                        &mut play.host,
                    )
                    .unwrap()
            );
            assert_eq!(play.preview(), &last);
        }
        play.motion(MOUSE, play.screen(WIRE_MIDPOINT));
        assert_eq!(play.preview().cubic[3], WIRE_MIDPOINT);
    }
    play.motion(MOUSE, play.screen(INPUT_ANCHOR));
    assert_eq!(play.preview().cubic[3], INPUT_ANCHOR);
    play.focus_graph();
    play.dispatch(
        InputDeviceId::DEFAULT,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            repeat: false,
        },
    );
    assert!(play.graph.connection_preview().is_none());
    assert_transaction(&play.host.transactions, EditPhase::Cancel);
    play.assert_sticks(MOVING);
}

#[test]
fn transfer_and_stale_terminals_preserve_sibling_drags_through_graph_undo_redo() {
    let mut play = PlayInEditor::new();
    play.begin_drags();
    let root = play.ui.root();
    let canvas = play.owners[2];
    let output = play.screen(OUTPUT_ANCHOR);
    let input = play.screen(INPUT_ANCHOR);
    let preview = play.preview().clone();

    let kind = DragKindId(7);
    let mut palette = UiTree::new();
    let source = palette.spawn(NodeKind::Box, Default::default());
    palette.set_drag_source(source, Some(DragPayload::new(kind, 1)));
    play.ui.tree.set_drop_target(
        canvas,
        Some(DropTarget {
            accepts: [kind].into_iter().collect(),
            zones: DropZones::Vertical,
            allow_ui_descendant: false,
        }),
    );
    let transfer = PointerSequenceKey {
        device: InputDeviceId(33),
        pointer: MOUSE.1,
        button: PRIMARY,
        sequence: PhysicalSequenceId(8),
    };
    let seat = SeatId(4);
    let gesture = palette
        .begin_pointer_sequence(source, seat, transfer, [10.0; 2], 1)
        .unwrap();
    palette
        .register_transfer_drag_candidate(gesture, source, 0, 6.0, false)
        .unwrap();
    assert!(palette.seal_pointer_sequence(gesture).is_empty());
    let _ = palette.advance_pointer_sequence(transfer, [20.0, 10.0], 2);
    let (handoff, session) = palette.take_transfer_drag(transfer).unwrap();
    assert_eq!(handoff.key(), transfer);
    assert_eq!(handoff.seat, seat);
    play.ui
        .tree
        .resume_transfer_drag(root, handoff, session, input)
        .unwrap();
    assert_eq!(
        play.ui
            .tree
            .dispatch_transfer_drag(
                root,
                transfer,
                PointerPhase::Move([10.0, 0.0]),
                input,
                Default::default(),
            )
            .target,
        Some(canvas)
    );
    assert!(
        !play
            .ui
            .tree
            .dispatch_transfer_drag(
                root,
                PointerSequenceKey {
                    sequence: PhysicalSequenceId(7),
                    ..transfer
                },
                PointerPhase::Up(PRIMARY),
                input,
                Default::default(),
            )
            .consumed
    );
    assert!(play.ui.tree.transfer_drag(transfer).is_some());
    assert_eq!(
        play.ui
            .tree
            .dispatch_transfer_drag(
                root,
                transfer,
                PointerPhase::Up(PRIMARY),
                input,
                Default::default(),
            )
            .target,
        Some(canvas)
    );
    assert!(play.ui.tree.transfer_drag(transfer).is_none());
    assert!(
        matches!(play.ui.tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::DragDrop { target, .. }] if *target == canvas
        )
    );
    assert!(matches!(
        palette.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::DragEnd { .. }]
    ));
    play.assert_drag_captures();
    play.assert_sticks(MOVING);
    assert_eq!(play.preview(), &preview);

    play.focus_graph();
    play.motion(MOUSE, input);
    play.dispatch(
        InputDeviceId::DEFAULT,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            repeat: false,
        },
    );
    assert!(play.graph.connection_preview().is_none());
    assert_transaction(&play.host.transactions, EditPhase::Cancel);
    play.assert_sticks(MOVING);

    let first = PointerSequenceKey {
        device: MOUSE.0,
        sequence: PhysicalSequenceId(20),
        ..transfer
    };
    let next = PointerSequenceKey {
        sequence: PhysicalSequenceId(21),
        ..first
    };
    let send = |play: &mut PlayInEditor, seq, event| {
        play.dispatch_with_sequence(MOUSE.0, event, Some(seq))
    };
    let start = |play: &mut PlayInEditor, seq| {
        assert_eq!(
            send(play, seq, PointerPhase::Down(PRIMARY).at(MOUSE.1, output)).target,
            Some(canvas)
        );
        let delta = [input[0] - output[0], input[1] - output[1]];
        send(play, seq, PointerPhase::Move(delta).at(MOUSE.1, input));
        assert_eq!(
            play.preview().target,
            Some(ConnectionTarget::Valid {
                port: INPUT,
                draft: DRAFT
            })
        );
    };
    start(&mut play, first);
    play.dispatch(
        InputDeviceId::DEFAULT,
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
    );
    assert!(play.graph.connection_preview().is_none());
    assert_transaction(&play.host.transactions[3..], EditPhase::Cancel);
    assert!(play.host.edges.is_empty());
    start(&mut play, next);
    for event in [
        PointerPhase::Up(PRIMARY).at(MOUSE.1, input),
        InputEvent::PointerCancel { id: MOUSE.1 },
    ] {
        assert!(send(&mut play, first, event).suppressed);
        play.assert_drag_captures();
        assert_eq!(play.preview().cubic[3], INPUT_ANCHOR);
    }
    send(
        &mut play,
        next,
        PointerPhase::Up(PRIMARY).at(MOUSE.1, input),
    );
    assert_transaction(&play.host.transactions[6..], EditPhase::Commit);
    assert!(play.graph.connection_preview().is_none());
    let [edge] = play.host.edges.as_slice() else {
        panic!("expected one committed edge")
    };
    let edge = edge.clone();
    assert_eq!((edge.from(), edge.to()), (OUTPUT, INPUT));
    play.apply_host_edges();
    assert_eq!(play.graph.snapshot().edges().next(), Some(&edge));
    assert_eq!(play.host.edges.pop(), Some(edge.clone()));
    play.apply_host_edges();
    assert_eq!(play.graph.snapshot().edges().count(), 0);
    play.host.edges.push(edge.clone());
    play.apply_host_edges();
    assert_eq!(play.graph.snapshot().edges().next(), Some(&edge));
    assert!(play.graph.connection_preview().is_none());
    assert_eq!(play.host.transactions.len(), 9);
    play.assert_sticks(MOVING);
    for (device, pointer) in [MOVE, AIM] {
        assert!(
            play.ui
                .tree
                .pointer_capture_for_device(device, pointer)
                .is_some()
        );
    }
}

#[test]
fn telemetry_at_120_hz_preserves_layout_and_the_active_graph_view() {
    let mut play = PlayInEditor::new();
    play.begin_drags();
    let mut meter = ResourceBar::new(
        1.0,
        0.0,
        TrailDecay::Linear {
            units_per_second: 0.25,
        },
    );
    assert!(
        play.hud_meter
            .project_resource(&mut play.ui.tree, meter.project())
    );
    play.ui.pump(Duration::ZERO).unwrap();
    let ghost = child_part(&play.ui, node(&play.ui, "health"), "ghost_trail");
    let ghost_bounds = play.ui.tree.bounds(ghost).unwrap();
    let viewport = play.graph.viewport();
    let view = (play.graph.view().center(), play.graph.view().zoom());
    let preview = play.preview().clone();
    let snapshot = play.graph.snapshot().clone();
    assert_eq!(play.ui.tree.bounds(play.owners[2]), Some(viewport));

    let dt = Duration::from_secs_f64(1.0 / 120.0);
    meter.set_current(0.5);
    for step in 1..=120 {
        meter.tick(dt.as_secs_f32());
        assert!(
            play.hud_meter
                .project_resource(&mut play.ui.tree, meter.project())
        );
        let frame = play.ui.pump(dt).unwrap();
        assert!(frame.repainted, "telemetry must repaint on frame {step}");
        assert_eq!(frame.stats.layout_passes, 0, "telemetry frame {step}");
        assert_eq!(play.ui.tree.bounds(ghost), Some(ghost_bounds));
        assert_eq!(play.ui.tree.bounds(play.owners[2]), Some(viewport));
        assert_eq!(play.graph.viewport(), viewport);
        assert_eq!((play.graph.view().center(), play.graph.view().zoom()), view);
        assert_eq!(play.preview(), &preview);
        assert_eq!(play.graph.snapshot(), &snapshot);
        play.assert_drag_captures();
        play.assert_sticks(MOVING);
    }
    let width = play.ui.tree.paint_bounds(ghost).unwrap().width;
    assert!((width / ghost_bounds.width - 0.75).abs() < 0.0001);
    let input = play.screen(INPUT_ANCHOR);
    assert_eq!(play.graph.hit_test(input), GraphHit::Port(INPUT));
    play.motion(MOUSE, input);
    assert_eq!(play.preview().cubic[3], INPUT_ANCHOR);
    play.cancel(MOUSE);
    assert!(play.host.edges.is_empty());
}

#[test]
fn second_touch_cannot_claim_a_busy_stick_and_can_tap() {
    let mut play = PlayInEditor::new();
    let [point, _] = play.stick_origins();
    play.pointer(MOVE, PointerPhase::Down(PRIMARY), point);
    play.pointer(AIM, PointerPhase::Down(PRIMARY), point);
    assert_eq!(play.sticks[0].active_pointer(), Some(MOVE.1));
    let secondary = play
        .ui
        .tree
        .pointer_gesture_for_device(play.ui.root(), AIM.0, AIM.1, PRIMARY)
        .unwrap();
    let sequence = play.ui.tree.gesture_arena().sequence(secondary).unwrap();
    assert!(!sequence.click_suppressed);
    let _ = play.ui.tree.dispatch_with_pointer_options(
        play.ui.root(),
        PointerPhase::Up(PRIMARY).at(AIM.1, point),
        Default::default(),
        PointerDispatchOptions {
            device: Some(AIM.0),
            ..Default::default()
        },
    );
    assert!(
        matches!(play.ui.tree.pending_actions(), [UiAction::Trigger { action: CLICK, source, .. }] if *source == play.owners[0])
    );
    play.ui.tree.drain_actions().for_each(drop);
    play.cancel(MOVE);
    play.pointer(AIM, PointerPhase::Down(PRIMARY), point);
    assert_eq!(play.sticks[0].active_pointer(), Some(AIM.1));
}
