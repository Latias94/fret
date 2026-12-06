use std::sync::{Arc, Mutex};

use allocation_counter::measure;
use fret_base::BaseRuntime;
use fret_core::{
    EditPhase, GestureSpec, InputDeviceId, InputEvent, NodeId, NodeKind, NodeStyle,
    PhysicalSequenceId, PointerButton, PointerId, SeatId, SequencePhase, UiAction, UiTree,
    input::{
        DragKindId, DragPayload, DropTarget, GestureDelivery, PointerPhase, PointerSequenceKey,
    },
    layout::{LayoutPass, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
};
use fret_data::{DataStore, parse_blueprint};
use fret_render::{DrawList, Rect};

#[derive(Default)]
struct Work(Mutex<CoreFrameStats>);

impl UiObserver for Work {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().unwrap() = stats;
    }
}

#[test]
fn warmed_gesture_phases_allocate_nothing_and_skip_unrelated_subtrees() {
    let small = measure_dispatch(100);
    let large = measure_dispatch(10_000);
    assert_eq!(small, large, "hit work changed with unrelated subtree size");
    assert!(
        large[0] > 0 && large.iter().sum::<usize>() <= 48,
        "{large:?}"
    );
}

fn measure_dispatch(unrelated: usize) -> [usize; 4] {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let amount = store.path("amount");
    assert!(store.set(amount, 20.0.into()));
    let mut base = BaseRuntime::default();
    let mount = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
@fret(1)
template Main {
    drag_number {
        value <=> amount
        box @part(handle) { key: "handle"; width: 120px; height: 30px; }
        text_input @part(input) { width: 48px; height: 30px; }
    }
}
"#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 120.0])));
    let handle = tree.find_by_key(root, "handle").unwrap();
    // This later sibling is visited first. Its clip rejects the entire unrelated branch.
    let branch = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.clip_children = true),
        )
        .unwrap();
    tree.node_mut(branch)
        .unwrap()
        .set_bounds(Rect::new(200.0, 0.0, 120.0, 100.0))
        .unwrap();
    for _ in 1..unrelated {
        let node = tree
            .spawn_child(branch, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(200.0, 0.0, 80.0, 60.0))
            .unwrap();
    }
    assert_eq!(tree.children(branch).len(), unrelated - 1);
    assert!(tree.routing_trace().is_none() && tree.diagnostic_sink().is_none());

    let press = PointerButton::Primary;
    let pointer = PointerId::Touch(1);
    let down = || PointerPhase::Down(press).at(pointer, [12.0, 12.0]);
    let moved = || PointerPhase::Move([14.0, 0.0]).at(pointer, [26.0, 12.0]);
    let up = || PointerPhase::Up(press).at(pointer, [26.0, 12.0]);
    let cancel = || InputEvent::PointerCancel { id: pointer };
    let dispatch = |tree: &mut UiTree, store: &mut DataStore, base: &mut BaseRuntime, event| {
        base.dispatch(tree, store, root, event, Default::default())
    };
    let observer = Arc::new(Work::default());
    let list = DrawList::new();
    tree.set_observer(Some(observer.clone()));
    let mut result = [0; 4];
    let steps = [down(), moved(), up(), down(), moved(), cancel()];
    for round in 0..4 {
        let mut gesture = None;
        let mut phases = Vec::new();
        for (step, event) in steps.iter().enumerate() {
            let mut response = None;
            tree.observe_frame(&list);
            let allocations = measure(|| {
                response = Some(dispatch(&mut tree, &mut store, &mut base, event.clone()))
            });
            tree.observe_frame(&list);
            let stats = *observer.0.lock().unwrap();
            if step % 3 == 0 {
                assert_eq!(response.unwrap().target, Some(handle));
                gesture = tree.pointer_gesture(root, pointer, press);
                assert!(gesture.is_some());
            } else if step % 3 == 1 {
                let winner = tree
                    .gesture_arena()
                    .winner_registration(gesture.unwrap())
                    .unwrap();
                assert_eq!(winner.owner.node, handle);
                assert!(matches!(winner.spec, GestureSpec::AxisDrag { .. }));
            } else {
                let phase = if step == 2 {
                    SequencePhase::Ended
                } else {
                    SequencePhase::Cancelled
                };
                assert_eq!(
                    tree.gesture_arena()
                        .sequence(gesture.unwrap())
                        .unwrap()
                        .phase,
                    phase
                );
                assert!(tree.pointer_capture(pointer).is_none());
                let terminal = if step == 2 {
                    EditPhase::Commit
                } else {
                    EditPhase::Cancel
                };
                phases.extend(tree.drain_actions().filter_map(|action| match action {
                    UiAction::SetPath { phase, .. } => Some(phase),
                    _ => None,
                }));
                assert_eq!(phases, [EditPhase::Begin, EditPhase::Live, terminal]);
                phases.clear();
                // Settle the host-bound write so the next press starts a fresh transaction.
                base.cancel_mount_edits(&mut tree, &mount);
                tree.drain_actions().for_each(drop);
            }
            phases.extend(tree.drain_actions().filter_map(|action| match action {
                UiAction::SetPath { phase, .. } => Some(phase),
                _ => None,
            }));
            if round >= 2 {
                let phase = ["Down", "Move", "Up", "Down", "Move", "Cancel"][step];
                assert_eq!(allocations.count_total, 0, "{phase}: {allocations:?}");
                let index = [0, 1, 2, 0, 1, 3][step];
                result[index] = result[index].max(stats.hit_visits);
            }
        }
    }
    println!(
        "{unrelated} unrelated nodes: Down/Move/Up/Cancel allocations=[0, 0, 0, 0], hit visits={result:?}"
    );
    result
}

fn bounded_tree() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 60.0, 60.0))
        .unwrap();
    (tree, root)
}

#[test]
fn warmed_three_handle_handoffs_and_origin_inbox_drain_allocate_nothing() {
    const HANDLES: [u64; 3] = [41, 42, 43];
    const KIND: DragKindId = DragKindId(9);
    let (mut origin, source) = bounded_tree();
    let (mut receiver, target) = bounded_tree();
    origin.set_drag_source(source, Some(DragPayload::with_handles(KIND, HANDLES)));
    receiver.set_drop_target(target, Some(DropTarget::new(KIND)));
    let mut round = |sequence| {
        let key = PointerSequenceKey {
            device: InputDeviceId(1),
            pointer: PointerId::Touch(5),
            button: PointerButton::Primary,
            sequence: PhysicalSequenceId(sequence),
        };
        let id = origin
            .begin_pointer_sequence(source, SeatId::PRIMARY, key, [10.0; 2], 1)
            .unwrap();
        origin
            .register_transfer_drag_candidate(id, source, 0, 6.0, false)
            .unwrap();
        assert!(origin.seal_pointer_sequence(id).is_empty());
        assert_eq!(
            origin
                .advance_pointer_sequence(key, [20.0, 10.0], 2)
                .iter()
                .filter(|event| matches!(event.delivery, GestureDelivery::Begin { .. }))
                .count(),
            1
        );
        let (handoff, drag) = origin.take_transfer_drag(key).unwrap();
        assert_eq!(drag.payload().handles.as_slice(), HANDLES);
        assert!(!drag.payload().handles.spilled());
        receiver
            .resume_transfer_drag(target, handoff, drag, [15.0; 2])
            .unwrap();
        for (phase, point) in [
            (PointerPhase::Move([1.0; 2]), [16.0; 2]),
            (PointerPhase::Up(key.button), [16.0; 2]),
        ] {
            assert_eq!(
                receiver
                    .dispatch_transfer_drag(target, key, phase, point, Default::default())
                    .target,
                Some(target)
            );
        }
        let mut delivered = receiver.drain_actions();
        assert!(
            matches!(delivered.next(), Some(UiAction::DragDrop { payload, .. }) if payload.handles.as_slice() == HANDLES && !payload.handles.spilled())
        );
        assert!(delivered.next().is_none());
        drop(delivered);
        assert!(origin.has_pending_drag_events());
        let mut returned = origin.drain_actions();
        assert!(
            matches!(returned.next(), Some(UiAction::DragEnd { payload, destination, .. }) if payload.handles.as_slice() == HANDLES && !payload.handles.spilled() && destination.is_valid_in(&receiver))
        );
        assert!(returned.next().is_none());
    };
    round(1);
    round(2);
    let counts = [3, 4].map(|id| measure(|| round(id)).count_total);
    assert_eq!(counts, [0, 0]);
    println!(
        "3-handle cross-tree handoff, delivery, and origin drain: warmed allocations by round={counts:?}"
    );
}
