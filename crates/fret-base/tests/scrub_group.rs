use fret_base::{BaseRuntime, ControlId, WriteOutcome, WriteRejection};
use fret_core::{
    ChangeReason, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton,
    PointerId, TransactionId, UiAction, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, expr::VectorChannel, parse_blueprint, patch::MountedBlueprint,
};

const SKIN: &str = r#"
@fret(1)
extern position: Vec4
template Main {
    col {
        align-items: "start"
        drag_number { key: "x"; value <=> position.x; scrub-group: "position"; flex-direction: "row";
            box @part(handle) { width: 96px; height: 30px }
            text_input @part(input) { width: 48px; height: 30px }
        }
        drag_number { key: "y"; value <=> position.y; scrub-group: "position"; relative: false; flex-direction: "row";
            box { box @part(handle) { width: 96px; height: 30px } }
            text_input @part(input) { width: 48px; height: 30px }
        }
        drag_number { key: "z"; value <=> position.z; scrub-group: "position"; flex-direction: "row";
            box @part(handle) { width: 96px; height: 30px }
            text_input @part(input) { width: 48px; height: 30px }
        }
        box {
            drag_number { key: "w"; value <=> position.w; scrub-group: "position"; flex-direction: "row";
                box @part(handle) { width: 96px; height: 30px }
                text_input @part(input) { width: 48px; height: 30px }
            }
        }
    }
}
"#;

struct Ui {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    controls: [ControlId; 4],
}

impl Ui {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("position");
        assert!(store.set(path, UiValue::Vec4([10.0, 20.0, 30.0, 40.0])));
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let controls = ["x", "y", "z", "w"].map(|key| {
            base.control(tree.find_by_key(mount.root(), key).unwrap())
                .unwrap()
        });
        tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 180.0])));
        Self {
            tree,
            store,
            base,
            mount,
            controls,
        }
    }

    fn event(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) {
        self.event(phase.at(PointerId::Mouse, point));
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn accepted(&self) -> [f64; 4] {
        self.controls.map(|id| {
            self.base
                .state(id)
                .unwrap()
                .accepted_value()
                .as_f64()
                .unwrap()
        })
    }

    fn edits(
        &mut self,
    ) -> Vec<(
        NodeId,
        TransactionId,
        VectorChannel,
        EditPhase,
        EditMode,
        ChangeReason,
    )> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .filter_map(|action| match action {
                UiAction::SetPath {
                    source,
                    tx,
                    channel: Some(channel),
                    phase,
                    mode,
                    reason,
                    ..
                } => Some((source, tx, channel, phase, mode, reason)),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn swept_siblings_share_the_baselines_and_terminal_transaction() {
    use EditPhase::{Begin, Commit, Live};
    use VectorChannel::{X, Y, Z};

    let mut ui = Ui::new(SKIN);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
    ui.pointer(PointerPhase::Move([10.0, 0.0]), [22.0, 12.0]);
    let first = ui.edits();
    let [
        (_, tx, X, Begin, EditMode::RelativeDelta(0.0), _),
        (_, live, X, Live, EditMode::RelativeDelta(10.0), _),
    ] = first.as_slice()
    else {
        panic!("horizontal motion should edit only its origin: {first:?}");
    };
    assert_eq!(tx, live);
    let tx = *tx;

    // Coalesced motion crosses both eligible siblings before landing on a different parent.
    ui.pointer(PointerPhase::Move([0.0, 95.0]), [22.0, 107.0]);
    let crossed = ui.edits();
    assert!(crossed.iter().all(|edit| edit.1 == tx));
    let enrolled: Vec<_> = crossed
        .iter()
        .filter(|edit| edit.3 == Begin)
        .map(|e| e.2)
        .collect();
    assert_eq!(enrolled, [Y, Z]);
    assert!(
        crossed
            .iter()
            .any(|e| e.2 == Y && e.3 == Live && e.4 == EditMode::Absolute(30.0.into()))
    );
    assert!(
        crossed
            .iter()
            .any(|e| e.2 == Z && e.3 == Live && e.4 == EditMode::RelativeDelta(10.0))
    );

    ui.pointer(PointerPhase::Move([5.0, -60.0]), [27.0, 47.0]);
    let updated = ui.edits();
    assert_eq!(
        updated
            .iter()
            .map(|e| (e.1, e.2, e.3, e.4.clone()))
            .collect::<Vec<_>>(),
        [
            (tx, X, Live, EditMode::RelativeDelta(15.0)),
            (tx, Y, Live, EditMode::Absolute(35.0.into())),
            (tx, Z, Live, EditMode::RelativeDelta(15.0)),
        ]
    );

    ui.pointer(PointerPhase::Up(PointerButton::Primary), [27.0, 47.0]);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    let terminal = ui.edits();
    assert_eq!(
        terminal.iter().map(|e| (e.1, e.2, e.3)).collect::<Vec<_>>(),
        [(tx, X, Commit), (tx, Y, Commit), (tx, Z, Commit)]
    );
    assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
    for (index, value) in [25.0, 35.0, 45.0].into_iter().enumerate() {
        let key = ui
            .base
            .state(ui.controls[index])
            .unwrap()
            .edit_key()
            .unwrap();
        assert_eq!(key.tx, tx.0);
        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Accepted {
                canonical: value.into(),
                revision: 10,
            }
        ));
        if index < 2 {
            assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
        }
    }
    assert_eq!(ui.accepted(), [25.0, 35.0, 45.0, 40.0]);
}

#[test]
fn locked_mouse_motion_enrolls_rows_with_a_stationary_native_cursor() {
    use EditPhase::{Begin, Commit, Live};
    use VectorChannel::{X, Y, Z};

    let mut ui = Ui::new(SKIN);
    let origin = [12.0, 12.0];
    ui.pointer(PointerPhase::Down(PointerButton::Primary), origin);
    ui.pointer(PointerPhase::Move([10.0, 0.0]), [22.0, 12.0]);
    assert!(
        ui.tree
            .pointer_capture(PointerId::Mouse)
            .unwrap()
            .pointer_lock
    );
    let tx = ui.edits()[0].1;

    // Native pointer lock holds the reported cursor point while raw deltas
    // continue to advance the gesture's logical position.
    let locked = [22.0, 12.0];
    ui.pointer(PointerPhase::Move([0.0, 65.0]), locked);
    let crossed = ui.edits();
    assert_eq!(
        crossed
            .iter()
            .filter(|edit| edit.3 == Begin)
            .map(|edit| (edit.1, edit.2))
            .collect::<Vec<_>>(),
        [(tx, Y), (tx, Z)]
    );
    ui.pointer(PointerPhase::Move([5.0, 0.0]), locked);
    assert_eq!(
        ui.edits()
            .into_iter()
            .map(|edit| (edit.1, edit.2, edit.3))
            .collect::<Vec<_>>(),
        [(tx, X, Live), (tx, Y, Live), (tx, Z, Live)]
    );
    ui.pointer(PointerPhase::Up(PointerButton::Primary), locked);
    assert_eq!(
        ui.edits()
            .into_iter()
            .map(|edit| (edit.1, edit.2, edit.3))
            .collect::<Vec<_>>(),
        [(tx, X, Commit), (tx, Y, Commit), (tx, Z, Commit)]
    );
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
}

#[test]
fn escape_and_pointer_cancel_end_every_member_of_a_vertical_first_swipe() {
    for (cancel, reason) in [
        (
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
                repeat: false,
            },
            ChangeReason::Escape,
        ),
        (
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            },
            ChangeReason::CaptureLost,
        ),
    ] {
        let mut ui = Ui::new(SKIN);
        ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
        ui.pointer(PointerPhase::Move([0.0, 65.0]), [12.0, 77.0]);
        let begin: Vec<_> = ui
            .edits()
            .into_iter()
            .filter(|e| e.3 == EditPhase::Begin)
            .collect();
        assert_eq!(begin.len(), 3);
        let tx = begin[0].1;
        assert!(begin.iter().all(|edit| edit.1 == tx));

        ui.event(cancel);
        let cancelled = ui.edits();
        assert_eq!(cancelled.len(), 3);
        assert!(
            cancelled
                .iter()
                .all(|e| e.1 == tx && e.3 == EditPhase::Cancel && e.5 == reason)
        );
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        assert!(
            ui.controls
                .iter()
                .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
        );
        ui.pointer(PointerPhase::Up(PointerButton::Primary), [12.0, 77.0]);
        assert!(ui.edits().is_empty());
    }
}

#[test]
fn rejection_retires_the_whole_pending_scrub() {
    let mut ui = Ui::new(SKIN);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
    ui.pointer(PointerPhase::Move([12.0, 65.0]), [24.0, 77.0]);
    ui.edits();
    ui.pointer(PointerPhase::Up(PointerButton::Primary), [24.0, 77.0]);
    ui.edits();
    let [a, b, c] = ui.controls[..3]
        .try_into()
        .map(|ids: [ControlId; 3]| ids.map(|id| ui.base.state(id).unwrap().edit_key().unwrap()))
        .unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        a,
        WriteOutcome::Accepted {
            canonical: 22.0.into(),
            revision: 10,
        }
    ));
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        b,
        WriteOutcome::Rejected(WriteRejection {
            code: "blocked".into(),
            message: "Host rejected the group".into(),
        })
    ));
    assert!(!ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        c,
        WriteOutcome::Accepted {
            canonical: 42.0.into(),
            revision: 10,
        }
    ));
    assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
    assert!(ui.base.state(b.control).unwrap().issue().is_some());
    assert!(
        ui.controls
            .iter()
            .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
    );
}

#[test]
fn mounted_vector_channels_publish_together_or_roll_back_on_conflict() {
    for conflict in [false, true] {
        let source = SKIN
            .replace("extern position: Vec4", "state axes: Vec4 = position")
            .replace("value <=> position.", "value <=> axes.");
        let mut ui = Ui::new(&source);
        let root = ui.node("x");
        let axes = ui.mount.module_local_path(&ui.store, root, "axes").unwrap();
        ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
        ui.pointer(PointerPhase::Move([10.0, 65.0]), [22.0, 77.0]);
        ui.base
            .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
            .unwrap();
        let original = UiValue::Vec4([10.0, 20.0, 30.0, 40.0]);
        assert_eq!(ui.store.public_value(axes), Some(&original));
        let conflicting = UiValue::Vec4([10.0, 200.0, 30.0, 40.0]);
        if conflict {
            assert!(ui.store.set(axes, conflicting.clone()));
        }
        ui.pointer(PointerPhase::Up(PointerButton::Primary), [22.0, 77.0]);
        ui.base
            .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
            .unwrap();
        let expected = if conflict {
            conflicting
        } else {
            UiValue::Vec4([20.0, 30.0, 40.0, 40.0])
        };
        assert_eq!(ui.store.public_value(axes), Some(&expected));
        assert!(
            ui.controls
                .iter()
                .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
        );
    }
}

#[test]
fn retiring_an_enrolled_field_drops_the_whole_gesture_and_its_capture() {
    let mut ui = Ui::new(SKIN);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
    ui.pointer(PointerPhase::Move([10.0, 65.0]), [22.0, 77.0]);
    let begun = ui.edits();
    let tx = begun[0].1;
    let y = ui.node("y");
    ui.tree.retire_occupant(y).unwrap();
    ui.pointer(PointerPhase::Move([4.0, 0.0]), [26.0, 77.0]);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    ui.pointer(PointerPhase::Up(PointerButton::Primary), [26.0, 77.0]);
    let terminal = ui.edits();
    assert_eq!(terminal.len(), 3);
    assert!(
        terminal
            .iter()
            .all(|e| e.1 == tx && e.3 == EditPhase::Cancel)
    );
    assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
}

#[test]
fn read_only_siblings_are_skipped_and_local_members_share_the_receipt_barrier() {
    let source = SKIN
        .replace("value <=> position.y", "value: position.y")
        .replace("value <=> position.z", "default-value: 30.0");
    let mut ui = Ui::new(&source);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
    ui.pointer(PointerPhase::Move([10.0, 65.0]), [22.0, 77.0]);
    let x = ui.base.state(ui.controls[0]).unwrap().edit_key().unwrap();
    let z = ui.base.state(ui.controls[2]).unwrap().edit_key().unwrap();
    assert_eq!(x.tx, z.tx);
    assert!(ui.base.state(ui.controls[1]).unwrap().edit_key().is_none());
    assert!(ui.edits().iter().all(|edit| edit.2 == VectorChannel::X));
    ui.pointer(PointerPhase::Up(PointerButton::Primary), [22.0, 77.0]);
    assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        x,
        WriteOutcome::Accepted {
            canonical: 20.0.into(),
            revision: 10,
        }
    ));
    assert_eq!(ui.accepted(), [20.0, 20.0, 40.0, 40.0]);
    assert!(
        ui.controls
            .iter()
            .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
    );
}

#[test]
fn a_receipt_for_a_retired_scrub_member_disarms_its_pending_peers() {
    let mut ui = Ui::new(SKIN);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]);
    ui.pointer(PointerPhase::Move([10.0, 65.0]), [22.0, 77.0]);
    ui.edits();
    ui.pointer(PointerPhase::Up(PointerButton::Primary), [22.0, 77.0]);
    ui.edits();
    let x = ui.base.state(ui.controls[0]).unwrap().edit_key().unwrap();
    let y = ui.base.state(ui.controls[1]).unwrap().edit_key().unwrap();
    let retired = ui.node("y");
    ui.tree.retire_occupant(retired).unwrap();
    for key in [y, x] {
        assert!(!ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Accepted {
                canonical: 20.0.into(),
                revision: 10,
            }
        ));
    }
    assert_eq!(ui.accepted(), [10.0, 20.0, 30.0, 40.0]);
    assert!(
        ui.controls
            .iter()
            .all(|&id| ui.base.state(id).unwrap().edit_key().is_none())
    );
}

#[test]
fn a_warmed_vector_scrub_enrolls_and_moves_without_allocating() {
    let mut ui = Ui::new(SKIN);
    for round in 0..4 {
        for (phase, point) in [
            (PointerPhase::Down(PointerButton::Primary), [12.0, 12.0]),
            (PointerPhase::Move([10.0, 65.0]), [22.0, 77.0]),
            (PointerPhase::Move([4.0, -30.0]), [26.0, 47.0]),
            (PointerPhase::Up(PointerButton::Primary), [26.0, 47.0]),
        ] {
            let allocations = allocation_counter::measure(|| ui.pointer(phase, point));
            if round >= 2 {
                assert_eq!(allocations.count_total, 0, "{phase:?}: {allocations:?}");
            }
            ui.tree.drain_actions().for_each(drop);
        }
        for &id in &ui.controls[..3] {
            let state = ui.base.state(id).unwrap();
            assert!(ui.base.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                state.edit_key().unwrap(),
                WriteOutcome::Accepted {
                    canonical: state.draft_value().unwrap().clone(),
                    revision: state.revision() + 1,
                },
            ));
        }
    }
}
