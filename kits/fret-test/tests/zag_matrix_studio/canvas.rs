use std::{convert::Infallible, time::Duration};

use fret_a11y::accesskit::Role;
use fret_core::{
    EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, PointerButton, PointerId,
    PseudoState, SeatId, TransactionSink, UiAction, input::PointerPhase, semantics::SemanticsRole,
};
use fret_data::DataStore;
use fret_graph::{
    ConnectionRejectReason, EdgeDraft, GraphConfig, GraphController, GraphInput, GraphMount,
    GraphNode, GraphNodeId, GraphProjection, GraphSnapshot, GraphTransaction, GraphValidator,
};
use fret_render::Rect;
use fret_test::{Finder, FretTester};
use fret_timeline::{
    FrameRate, RulerLabel, TimelineCancel, TimelineController, TimelineKeyInput,
    TimelineKeyOutcome, TimelineMode, TimelineMount, TimelinePane, TimelineSnapshot, TimelineTrack,
    TimelineTransaction, TrackId,
};

use super::{keyed, live_access::LiveAccess, mount_registry_fixture};

struct Journal<Edit>(Vec<Edit>);

impl<Edit> TransactionSink<Edit> for Journal<Edit> {
    type Receipt = ();
    type Rejection = Infallible;

    fn apply(&mut self, edit: Edit) -> Result<(), Self::Rejection> {
        self.0.push(edit);
        Ok(())
    }
}

struct GraphHost;

impl GraphValidator for GraphHost {
    fn can_connect(&self, _: &GraphSnapshot, _: EdgeDraft) -> Result<(), ConnectionRejectReason> {
        Ok(())
    }
}

fn mount(source: &str, store: DataStore) -> FretTester {
    let mut ui = mount_registry_fixture("studio", "Main", source.to_owned(), (560.0, 280.0), store);
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn press(ui: &mut FretTester, code: KeyCode) {
    let stroke = KeyStroke::logical(code, Modifiers::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    ui.pump(Duration::ZERO).unwrap();
}

#[test]
fn node_graph_minimap_and_canvas_focus_keep_the_active_node_through_cancel_and_nudge() {
    let texture = GraphNodeId(1);
    let baseline = [0.0, 0.0];
    let snapshot = GraphSnapshot::new(
        [
            GraphNode::new(texture, "Texture", baseline, [96.0, 56.0]),
            GraphNode::new(GraphNodeId(2), "Material", [150.0, 0.0], [96.0, 56.0]),
        ],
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
    let projection = store.path("graph.view");
    assert!(store.set(projection, GraphProjection::read(&graph).to_value()));
    let mut ui = mount(
        r#"@fret(1)

import { NodeGraph, GraphViewState } from "@fret_ui/studio/components/node_graph.fret"

extern readonly graph: GraphViewState = "graph.view"

export component Main() {
    state minimap: Bool = false
    NodeGraph(projection: graph, show_minimap_toggle: true, minimap <=> minimap, h: 260px)
}
"#,
        store,
    );
    let canvas = keyed(&ui, "graph-canvas");
    let feedback = ui
        .tree
        .find_by_key(ui.root(), "graph-feedback")
        .expect("decorative graph focus ring");
    let minimap = Finder::Label("Minimap").find(&ui.snapshot())[0];
    assert!(graph.set_viewport(ui.tree.bounds(canvas).unwrap()));
    assert!(graph.set_view([125.0, 28.0], 1.0));
    let binding = ui
        .with_mount(|tree, store, _, mounted| {
            GraphMount::bind(tree, store, mounted, canvas, projection)
        })
        .unwrap()
        .unwrap();
    let publish = |ui: &mut FretTester, graph: &GraphController| {
        assert!(
            ui.with_mount(|tree, store, _, mounted| {
                binding.publish(graph, tree, store, mounted)
            })
            .unwrap()
        );
        ui.pump(Duration::ZERO).unwrap();
    };
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(minimap));
    press(&mut ui, KeyCode::Space);
    assert!(ui.tree.pseudo_state(minimap).contains(PseudoState::CHECKED));
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(canvas));
    assert!(
        ui.tree
            .style(feedback)
            .unwrap()
            .decoration
            .unwrap()
            .ring_width
            > 0.0
    );

    let mut journal = Journal(Vec::<GraphTransaction>::new());
    let mut live = LiveAccess::new(&ui);
    assert_eq!(live.focus(), Some(live.id(canvas)));
    let start = graph
        .view()
        .data_to_screen([48.0, 28.0])
        .map(|value| value as f32);
    let end = [start[0] + 34.0, start[1] + 18.0];
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    for (phase, point, routed) in [
        (
            PointerPhase::Down(button),
            start,
            GraphInput::Press {
                pointer,
                button,
                position: start,
                modifiers: Modifiers::default(),
                space_held: false,
                selection_tool: Default::default(),
            },
        ),
        (
            PointerPhase::Move([34.0, 18.0]),
            end,
            GraphInput::Move {
                pointer,
                position: end,
            },
        ),
    ] {
        assert_eq!(ui.dispatch(phase.at(pointer, point)).target, Some(canvas));
        assert!(
            graph
                .handle_input(routed, &GraphHost, &mut journal)
                .unwrap()
        );
    }
    assert_ne!(graph.snapshot().node(texture).unwrap().position, baseline);
    publish(&mut ui, &graph);
    live.replay(&ui);
    assert_eq!(
        live.node(canvas).data().description(),
        Some("Active node: Texture")
    );

    // Route consumed canvas shortcuts before Core's default spatial navigation.
    let route_key =
        |ui: &FretTester, graph: &mut GraphController, journal: &mut Journal<_>, key, pressed| {
            assert_eq!(ui.tree.focused(), Some(canvas));
            assert!(
                graph
                    .handle_input(
                        GraphInput::Key {
                            key,
                            modifiers: Modifiers::default(),
                            pressed
                        },
                        &GraphHost,
                        journal,
                    )
                    .unwrap()
            );
        };
    route_key(&ui, &mut graph, &mut journal, KeyCode::Escape, true);
    ui.dispatch(PointerPhase::Up(button).at(pointer, end));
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
    assert_eq!(graph.snapshot().node(texture).unwrap().position, baseline);
    assert_eq!(
        journal
            .0
            .iter()
            .map(|entry| entry.phase)
            .collect::<Vec<_>>(),
        [EditPhase::Begin, EditPhase::Live, EditPhase::Cancel]
    );
    let cancelled = journal.0[0].id;
    assert!(journal.0.iter().all(|entry| entry.id == cancelled));
    for pressed in [true, false] {
        route_key(
            &ui,
            &mut graph,
            &mut journal,
            KeyCode::Arrow(NavDirection::Right),
            pressed,
        );
    }
    assert_eq!(
        graph.snapshot().node(texture).unwrap().position,
        [10.0, 0.0]
    );
    let [begin, update, commit] = &journal.0[3..] else {
        panic!("one keyboard edit expected, got {:?}", journal.0);
    };
    assert_eq!(
        [begin.phase, update.phase, commit.phase],
        [EditPhase::Begin, EditPhase::Live, EditPhase::Commit]
    );
    assert_eq!([begin.id, update.id], [commit.id; 2]);
    assert_ne!(commit.id, cancelled);
    publish(&mut ui, &graph);
    live.replay(&ui);
    assert_eq!(
        live.node(canvas).data().description(),
        Some("Active node: Texture")
    );
    assert_eq!(ui.tree.focused(), Some(canvas));
    assert_eq!(live.focus(), Some(live.id(canvas)));
}

#[test]
fn timeline_editor_switches_the_focused_tool_and_retries_a_cancelled_scrub_by_keyboard() {
    let track = TrackId(1);
    let snapshot = TimelineSnapshot::new(vec![TimelineTrack::group(track, "Camera rig")]).unwrap();
    let mut timeline = TimelineController::new(snapshot);
    timeline.set_frame_rate(FrameRate::Fps24);
    let mut store = DataStore::new();
    let binding = TimelineMount::new(&mut store, "timeline", RulerLabel::Timecode);
    binding.publish(&timeline, &mut store, Rect::default());
    let mut ui = mount(
        r#"@fret(1)

import { TimelineEditor, TimelineTrackRow, TimelineRulerTick } from "@fret_ui/studio/components/timeline_editor.fret"

extern readonly rows: List<TimelineTrackRow> = "timeline.rows"

extern readonly ruler: List<TimelineRulerTick> = "timeline.ruler"

extern readonly playhead: Number = "timeline.playhead"

extern readonly mode: String = "timeline.mode"

action change_mode(String)

export component Main() {
    TimelineEditor(rows: rows, ruler: ruler, playhead: playhead, mode: mode, h: 260px) {
        on mode_change(next) => emit change_mode(next)
    }
}
"#,
        store,
    );
    let [sheet, curve] = ["timeline-dope-sheet", "timeline-curve-editor"]
        .map(|key| ui.tree.find_by_key(ui.root(), key).unwrap());
    let mut live = LiveAccess::new(&ui);
    let old_sheet = live.id(sheet);
    assert_eq!(live.node(sheet).data().label(), Some("Keyframe tracks"));
    assert!(ui.tree.set_focus_in(ui.root(), sheet));
    let curve_choice = Finder::Label("Curve").and(Finder::Role(SemanticsRole::RadioButton));
    ui.click(&curve_choice, true).unwrap();
    let [
        UiAction::Trigger {
            action,
            payload: Some(payload),
            ..
        },
    ]: [UiAction; 1] = ui.take_output().actions.try_into().unwrap()
    else {
        panic!("expected a view mode proposal");
    };
    assert_eq!(
        ui.store.action_interner().resolve(action),
        Some("change_mode")
    );
    assert_eq!(payload.as_str(), Some("CurveEditor"));
    assert!(ui.tree.is_painted(sheet) && !ui.tree.is_painted(curve));
    timeline.set_mode(TimelineMode::CurveEditor);
    let flush = |ui: &mut FretTester, timeline: &TimelineController, pane| {
        ui.with_mount(|tree, store, base, mounted| {
            binding.flush(timeline, pane, base, tree, store, mounted)
        })
        .unwrap()
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();
    };
    flush(&mut ui, &timeline, Rect::default());
    let pane = ui.tree.bounds(curve).unwrap();
    flush(&mut ui, &timeline, pane);
    assert!(!ui.tree.is_painted(sheet) && ui.tree.is_painted(curve));
    live.replay(&ui);
    assert!(live.by_id(old_sheet).is_none());
    assert_eq!(live.node(curve).data().label(), Some("Value curves"));
    let selected = curve_choice.find(&ui.snapshot())[0];
    assert_eq!(live.node(selected).role(), Role::RadioButton);
    assert_eq!(
        live.node(selected).data().toggled(),
        Some(fret_a11y::accesskit::Toggled::True)
    );
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(curve));
    assert!(
        ui.tree
            .pseudo_state(curve)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    live.replay(&ui);
    assert_eq!(live.focus(), Some(live.id(curve)));

    let start = [pane.x + pane.width * 0.2, pane.y + pane.height * 0.5];
    let end = [pane.x + pane.width * 0.6, start[1]];
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    let dispatch = |ui: &mut FretTester, phase: PointerPhase, point| {
        assert_eq!(ui.dispatch(phase.at(pointer, point)).target, Some(curve));
    };
    dispatch(&mut ui, PointerPhase::Down(button), start);
    let scrub = timeline.begin_scrub(f64::from(start[0])).unwrap();
    dispatch(&mut ui, PointerPhase::Move([end[0] - start[0], 0.0]), end);
    let moved = timeline.scrub_to(scrub.id, f64::from(end[0])).unwrap();
    assert!(moved.time_secs > scrub.time_secs);
    flush(&mut ui, &timeline, pane);
    let playhead = keyed(&ui, "timeline-playhead");
    let assert_frame = |ui: &FretTester, expected: &str| {
        assert!(
            matches!(ui.tree.text_content(playhead), Some(fret_core::text::TextContent::Plain(value)) if value == expected)
        );
    };
    assert_frame(&ui, &format!("Frame {:.0}", moved.time_secs * 24.0));
    let mut journal = Journal(Vec::<TimelineTransaction>::new());
    let mut keyboard = |ui: &FretTester, timeline: &mut TimelineController, key: KeyCode| {
        assert_eq!(ui.tree.focused(), Some(curve));
        timeline
            .handle_key(
                TimelineKeyInput {
                    key: &key,
                    modifiers: Modifiers::default(),
                    seat: SeatId::PRIMARY,
                    pane: TimelinePane::CurveEditor,
                    bounds: pane,
                },
                &mut journal,
            )
            .unwrap()
    };
    assert!(matches!(keyboard(&ui, &mut timeline, KeyCode::Escape),
        TimelineKeyOutcome::Cancelled(TimelineCancel::Scrub(cancelled))
            if cancelled.id == scrub.id && cancelled.phase == EditPhase::Cancel && cancelled.time_secs == 0.0
    ));
    dispatch(&mut ui, PointerPhase::Up(button), end);
    assert!(timeline.commit_scrub(scrub.id).is_none());
    flush(&mut ui, &timeline, pane);
    assert_frame(&ui, "Frame 0");
    assert_eq!(
        keyboard(&ui, &mut timeline, KeyCode::Arrow(NavDirection::Right)),
        TimelineKeyOutcome::Playhead(1.0 / 24.0)
    );
    flush(&mut ui, &timeline, pane);
    assert_frame(&ui, "Frame 1");
    assert!(journal.0.is_empty());
    assert_eq!(ui.tree.focused(), Some(curve));
    live.replay(&ui);
    assert_eq!(live.focus(), Some(live.id(curve)));
}
