use fret_base::WriteRejection;
use fret_core::input::{DragKindId, DragPayload, DropTarget, GestureDelivery, PointerSequenceKey};
use fret_core::{EditMode, GestureSpec, SeatId, UiValue};
use fret_inspector::{
    DocumentEdit, DocumentId, EditHistory, EditReceipt, EditValue, TargetEdit, TargetId, TargetRef,
    TransactionSink,
};

use super::*;
use crate::session::input::surface_input;
use crate::session::{ClipboardService, HostApp};

const KIND: DragKindId = DragKindId(1);
const HANDLES: [[u64; 3]; 2] = [[11, 22, 33], [44, 55, 66]];

struct Document([f64; 2]);

#[derive(Default)]
struct App(Vec<UiAction>);

impl HostApp for App {
    fn unhandled_action(&mut self, surface: SurfaceId, action: UiAction) {
        assert_eq!(surface, SurfaceId::ROOT);
        self.0.push(action);
    }

    fn on_error(&mut self, window: HostWindowId, message: &str) {
        panic!("{window:?}: {message}");
    }
}

impl TransactionSink<DocumentEdit> for Document {
    type Receipt = EditReceipt;
    type Rejection = WriteRejection;

    fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        let [first, second] = edit.changes.as_slice() else {
            panic!("two targets per edit")
        };
        assert_ne!(first.target, second.target);
        let mut next = self.0;
        for change in [first, second] {
            let index = change.target.target.0 as usize;
            assert_eq!(change.before, EditValue::Field(self.0[index].into()));
            let EditValue::Field(UiValue::F64(value)) = change.after else {
                panic!("number required")
            };
            next[index] = value;
        }
        self.0 = next;
        Ok(EditReceipt { applied: edit })
    }
}

fn key(device: u64, pointer: u64, serial: u64) -> PointerSequenceKey {
    PointerSequenceKey {
        device: InputDeviceId(device),
        pointer: PointerId::Touch(pointer),
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(serial),
    }
}

#[test]
fn concurrent_primary_drags_survive_scope_and_transfer_changes_independently() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let amount = store.path("amount");
    assert!(store.set(amount, 10.0.into()));
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
@fret(1)
template Main {
    box {
        width: 100%; height: 100%; gap: 8px;
        toggle { key: "a"; box @part(trigger) { width: 45px; height: 30px; } }
        toggle { key: "b"; box @part(trigger) { width: 45px; height: 30px; } }
        drag_number {
            key: "edit"; value <=> amount; relative: true;
            box @part(handle) { key: "edit-handle"; width: 48px; height: 30px; }
            text_input @part(input) { width: 48px; height: 30px; }
        }
        box { key: "source-a"; width: 30px; height: 30px; }
        box { key: "source-b"; width: 30px; height: 30px; }
    }
}
"#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, mount.root());
    let root = ui.root;
    ui.layout(
        UiSurface::ScreenOverlay {
            width: 320.0,
            height: 140.0,
            scale_factor: 1.0,
        },
        &mut TextLayoutCache::new(),
    );
    let [a, b, edit, edit_handle, source_a, source_b] =
        ["a", "b", "edit", "edit-handle", "source-a", "source-b"]
            .map(|key| ui.tree.find_by_key(root, key).unwrap());
    let ids = [a, b, edit].map(|node| ui.controls.control(node).unwrap());
    let point = |node| {
        let bounds = ui.tree.bounds(node).unwrap();
        [bounds.x + 5.0, bounds.y + 10.0]
    };
    let [a_at, b_at, edit_at, ta_at, tb_at] = [a, b, edit_handle, source_a, source_b].map(point);
    let keys = [key(1, 5, 4), key(2, 5, 4)];
    let gestures = [(a, a_at), (b, b_at)]
        .into_iter()
        .zip(keys)
        .zip(ids)
        .map(|(((node, at), key), control)| {
            let id = ui
                .tree
                .begin_pointer_sequence(root, SeatId::PRIMARY, key, at, 1)
                .unwrap();
            let candidate = ui
                .controls
                .register_control_gesture(
                    &mut ui.tree,
                    id,
                    control,
                    node,
                    GestureSpec::FreeDrag { slop: 6.0 },
                    false,
                )
                .unwrap();
            assert!(ui.tree.seal_pointer_sequence(id).is_empty());
            assert_eq!(
                ui.controls
                    .advance_control_gestures(&mut ui.tree, key, [at[0] + 10.0, at[1]], 2)
                    .iter()
                    .filter(|event| matches!(event.delivery, GestureDelivery::Begin { .. }))
                    .map(|event| event.candidate)
                    .collect::<Vec<_>>(),
                [candidate]
            );
            id
        })
        .collect::<Vec<_>>();
    let finger_edit = PointerId::Touch(13);
    let send = |ui: &mut HostedSurface, phase, at| {
        surface_input(ui, &PointerPhase::at(phase, finger_edit, at), |_| None)
    };
    let primary = PointerButton::Primary;
    assert_eq!(
        send(&mut ui, PointerPhase::Down(primary), edit_at).target,
        Some(edit_handle)
    );
    let edit_gesture = ui.tree.pointer_gesture(root, finger_edit, primary).unwrap();
    let edit_to = [edit_at[0] + 10.0, edit_at[1]];
    send(&mut ui, PointerPhase::Move([10.0, 0.0]), edit_to);
    let tx = ui.controls.state(ids[2]).unwrap().edit_key().unwrap();
    for id in [gestures[0], gestures[1], edit_gesture] {
        let press = ui.tree.gesture_arena().sequence(id).unwrap();
        assert_eq!(press.seat, SeatId::PRIMARY);
        assert_eq!(press.phase, SequencePhase::Won);
        assert!(press.winner.is_some());
    }

    let mut receiver = UiTree::new();
    let dest = receiver.spawn(NodeKind::Box, NodeStyle::default());
    receiver
        .node_mut(dest)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 70.0, 70.0))
        .unwrap();
    receiver.set_drop_target(dest, Some(DropTarget::new(KIND)));
    let [transfer_a, transfer_b] = [key(1, 18, 8), key(2, 18, 9)];
    for (source, handles) in [source_a, source_b].into_iter().zip(HANDLES) {
        ui.tree
            .set_drag_source(source, Some(DragPayload::with_handles(KIND, handles)));
    }
    let start_transfer = |ui: &mut HostedSurface,
                          receiver: &mut UiTree,
                          source,
                          at: [f32; 2],
                          key: PointerSequenceKey,
                          time| {
        let id = ui
            .tree
            .begin_pointer_sequence(root, SeatId::PRIMARY, key, at, time)
            .unwrap();
        ui.tree
            .register_transfer_drag_candidate(id, source, 1, 6.0, false)
            .unwrap();
        assert!(ui.tree.seal_pointer_sequence(id).is_empty());
        assert_eq!(
            ui.tree
                .advance_pointer_sequence(key, [at[0] + 10.0, at[1]], time + 1)
                .iter()
                .filter(|event| matches!(event.delivery, GestureDelivery::Begin { .. }))
                .count(),
            1
        );
        let (handoff, drag) = ui.tree.take_transfer_drag(key).unwrap();
        assert_eq!(
            (handoff.device, handoff.pointer, handoff.sequence),
            (key.device, key.pointer, key.sequence)
        );
        receiver
            .resume_transfer_drag(dest, handoff, drag, [11.0; 2])
            .unwrap();
        assert_eq!(
            receiver
                .dispatch_transfer_drag(
                    dest,
                    key,
                    PointerPhase::Move([1.0; 2]),
                    [12.0; 2],
                    Default::default()
                )
                .target,
            Some(dest)
        );
    };
    let release = |receiver: &mut UiTree, key: PointerSequenceKey| {
        receiver.dispatch_transfer_drag(
            dest,
            key,
            PointerPhase::Up(key.button),
            [12.0; 2],
            Default::default(),
        )
    };
    let deliver_b = |receiver: &mut UiTree, key| {
        assert_eq!(release(receiver, key).target, Some(dest));
        let mut actions = receiver.drain_actions();
        assert!(
            matches!(actions.next(), Some(UiAction::DragDrop { payload, .. }) if payload.handles.as_slice() == HANDLES[1])
        );
        assert!(actions.next().is_none());
    };
    start_transfer(&mut ui, &mut receiver, source_a, ta_at, transfer_a, 3);
    start_transfer(&mut ui, &mut receiver, source_b, tb_at, transfer_b, 3);
    assert!(
        receiver.transfer_drag(transfer_a).is_some()
            && receiver.transfer_drag(transfer_b).is_some()
    );
    for wrong in [
        PointerSequenceKey {
            device: transfer_b.device,
            ..transfer_a
        },
        PointerSequenceKey {
            pointer: PointerId::Touch(19),
            ..transfer_a
        },
        PointerSequenceKey {
            button: PointerButton::Secondary,
            ..transfer_a
        },
        PointerSequenceKey {
            sequence: transfer_b.sequence,
            ..transfer_a
        },
    ] {
        assert!(!release(&mut receiver, wrong).consumed);
        assert!(
            receiver.transfer_drag(transfer_a).is_some()
                && receiver.transfer_drag(transfer_b).is_some()
        );
    }
    assert!(
        !receiver
            .dispatch_transfer_drag(
                dest,
                transfer_a,
                PointerPhase::Up(PointerButton::Secondary),
                [12.0; 2],
                Default::default()
            )
            .consumed
    );
    assert!(receiver.transfer_drag(transfer_a).is_some());

    let scope = Arc::new(());
    ui.tree
        .set_mount_interaction_limits(a, Arc::downgrade(&scope), 2, 2)
        .unwrap();
    let modal = ui
        .tree
        .spawn_child(a, NodeKind::Box, NodeStyle::default())
        .unwrap();
    ui.tree
        .node_mut(modal)
        .unwrap()
        .set_bounds(Rect::new(0.0, 35.0, 45.0, 35.0))
        .unwrap();
    ui.tree
        .open_layer(
            root,
            Layer::new(modal, LayerKind::Modal).with(|layer| layer.anchor = Some(a)),
        )
        .unwrap();
    assert_eq!(
        ui.tree.gesture_arena().sequence(gestures[0]).unwrap().phase,
        SequencePhase::Cancelled
    );
    assert_eq!(
        ui.tree.gesture_arena().sequence(gestures[1]).unwrap().phase,
        SequencePhase::Won
    );
    assert_eq!(
        ui.tree
            .gesture_arena()
            .sequence(edit_gesture)
            .unwrap()
            .phase,
        SequencePhase::Won
    );
    assert!(
        ui.controls
            .advance_control_gestures(&mut ui.tree, keys[0], [a_at[0] + 12.0, a_at[1]], 5)
            .is_empty()
    );
    let update =
        ui.controls
            .advance_control_gestures(&mut ui.tree, keys[1], [b_at[0] + 12.0, b_at[1]], 5);
    assert!(
        matches!(update.as_slice(), [event] if event.delivery == GestureDelivery::Update { delta: [2.0, 0.0] })
    );
    assert!(
        ui.tree
            .end_pointer_sequence(keys[1], [b_at[0] + 12.0, b_at[1]], 6, true)
            .iter()
            .any(|event| event.delivery == GestureDelivery::End)
    );
    deliver_b(&mut receiver, transfer_b);
    assert!(receiver.transfer_drag(transfer_a).is_some());
    assert!(receiver.transfer_drag(transfer_b).is_none());
    let next_transfer_b = key(2, 18, 10);
    start_transfer(&mut ui, &mut receiver, source_b, tb_at, next_transfer_b, 6);
    assert!(!release(&mut receiver, transfer_b).consumed);
    assert!(receiver.transfer_drag(next_transfer_b).is_some());
    assert_eq!(
        receiver
            .cancel_pointer_sequence(transfer_a)
            .iter()
            .filter(|event| event.delivery == GestureDelivery::Cancel)
            .count(),
        1
    );
    assert!(receiver.transfer_drag(transfer_a).is_none());
    assert!(receiver.transfer_drag(next_transfer_b).is_some());
    deliver_b(&mut receiver, next_transfer_b);

    let edit_final = [edit_to[0] + 5.0, edit_to[1]];
    send(&mut ui, PointerPhase::Move([5.0, 0.0]), edit_final);
    send(&mut ui, PointerPhase::Up(primary), edit_final);
    send(&mut ui, PointerPhase::Up(primary), edit_final);
    let mut app = App::default();
    assert!(
        super::super::drain_actions(
            &mut app,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            &mut ui,
            None,
            &mut Default::default(),
            &mut TextLayoutCache::new(),
        )
        .is_empty()
    );
    assert!(!ui.tree.has_input_output());
    let mut phases = Vec::new();
    let mut transfer_results = Vec::new();
    let mut history = EditHistory::<DocumentEdit>::default();
    let mut doc = Document([10.0, 30.0]);
    for action in app.0 {
        match action {
            UiAction::SetPath {
                tx: action_tx,
                phase,
                mode,
                ..
            } => {
                assert_eq!(action_tx.0, tx.tx);
                phases.push(phase);
                if phase == EditPhase::Commit {
                    let EditMode::RelativeDelta(delta) = mode else {
                        panic!("expected a relative scrub, got {mode:?}")
                    };
                    let changes = doc
                        .0
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| TargetEdit {
                            target: TargetRef {
                                document: DocumentId(1),
                                target: TargetId(index as u64),
                            },
                            before: EditValue::Field(value.into()),
                            after: EditValue::Field((value + delta).into()),
                        })
                        .collect();
                    history
                        .recording(&mut doc)
                        .apply(DocumentEdit {
                            label: "Scrub".into(),
                            path: "value".into(),
                            changes,
                        })
                        .unwrap();
                }
            }
            UiAction::DragCancel { payload, .. } => transfer_results.push((false, payload.handles)),
            UiAction::DragEnd {
                payload,
                destination,
                ..
            } => {
                assert!(destination.is_valid_in(&receiver));
                transfer_results.push((true, payload.handles));
            }
            action => panic!("leaked action {action:?}"),
        }
    }
    assert_eq!(
        transfer_results
            .iter()
            .map(|(delivered, payload)| (*delivered, payload.as_slice()))
            .collect::<Vec<_>>(),
        [
            (true, HANDLES[1].as_slice()),
            (false, HANDLES[0].as_slice()),
            (true, HANDLES[1].as_slice())
        ]
    );
    assert_eq!(
        phases,
        [
            EditPhase::Begin,
            EditPhase::Live,
            EditPhase::Live,
            EditPhase::Commit
        ]
    );
    assert_eq!(history.undo_len(), 1);
    assert_eq!(doc.0, [25.0, 45.0]);
    assert!(
        history
            .try_undo(|edits| {
                let [edit] = edits else {
                    panic!("one atomic undo")
                };
                doc.apply(edit.reversed()).map(|_| ())
            })
            .unwrap()
    );
    assert_eq!(doc.0, [10.0, 30.0]);
    println!(
        "(d) 3 concurrent PRIMARY winners, 1 scoped revoke, 1 sibling update, 6 rejected releases, 1 valid B release with A surviving, 1 transfer Cancel and 2 delivered 3-handle drops, 1 commit/Undo across 2 targets, 0 leaked actions"
    );
}
