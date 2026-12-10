use crate::fixture::find_by_key;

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
extern amount: Number
export component Main() {
    drag_number(value <=> amount) {
        row {
            row(key: "handle", w: 120px, h: 30px) as export part handle
            text_input(w: 48px, h: 30px) as export part input
        }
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
    let handle = find_by_key(&tree, &store, &mount, root, "handle").unwrap();
    register_unrelated_taps(&mut tree, root, unrelated);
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

fn register_unrelated_taps(tree: &mut UiTree, root: NodeId, unrelated: usize) {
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
    tree.set_strict_pointer_tap(branch, true);
    for _ in 1..unrelated {
        let node = tree
            .spawn_child(branch, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(200.0, 0.0, 80.0, 60.0))
            .unwrap();
        tree.set_strict_pointer_tap(node, true);
    }
    assert_eq!(tree.children(branch).len(), unrelated - 1);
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
fn warmed_inline_and_spilled_handoffs_and_origin_inbox_drain_allocate_nothing() {
    measure_handoff([41, 42, 43], false, 100);
    let small = measure_handoff([41, 42, 43, 44, 45], true, 100);
    let large = measure_handoff([41, 42, 43, 44, 45], true, 10_000);
    assert_eq!(
        small, large,
        "preview teardown work changed with unrelated strict taps"
    );
    assert!(
        large.into_iter().all(|visits| (1..=2).contains(&visits)),
        "strict-tap cleanup visited {large:?} nodes for single-node previews"
    );
}

fn measure_handoff<const N: usize>(
    handles: [u64; N],
    spilled: bool,
    unrelated: usize,
) -> [usize; 2] {
    const KIND: DragKindId = DragKindId(9);
    let (mut origin, source) = bounded_tree();
    let (mut receiver, target) = bounded_tree();
    register_unrelated_taps(&mut origin, source, unrelated);
    register_unrelated_taps(&mut receiver, target, unrelated);
    let payload = DragPayload::with_handles(KIND, handles);
    if spilled {
        assert!(payload.handles.spilled());
    } else {
        assert!(!payload.handles.spilled());
    }
    let storage = payload.handles.clone();
    origin.set_drag_source(source, Some(payload));
    receiver.set_drop_target(target, Some(DropTarget::new(KIND)));
    let assert_handles = |payload: &DragPayload| {
        assert_eq!(payload.handles.as_slice(), handles);
        assert_eq!(payload.handles.spilled(), spilled);
        if spilled {
            assert!(std::ptr::eq(payload.handles.as_slice(), storage.as_slice()));
        }
    };
    let round = |origin: &mut UiTree, receiver: &mut UiTree, sequence| {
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
        assert_handles(drag.payload());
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
        let Some(UiAction::DragDrop { payload, .. }) = delivered.next() else {
            panic!("expected a delivered drop");
        };
        assert_handles(&payload);
        assert!(delivered.next().is_none());
        drop(delivered);
        assert!(origin.has_pending_drag_events());
        let mut returned = origin.drain_actions();
        let Some(UiAction::DragEnd {
            payload,
            destination,
            ..
        }) = returned.next()
        else {
            panic!("expected a completed origin drag");
        };
        assert_handles(&payload);
        assert!(destination.is_valid_in(receiver));
        assert!(returned.next().is_none());
    };
    let origin_work = Arc::new(Work::default());
    let receiver_work = Arc::new(Work::default());
    origin.set_observer(Some(origin_work.clone()));
    receiver.set_observer(Some(receiver_work.clone()));
    let list = DrawList::new();
    let mut visits = [0; 2];
    for id in 1..=4 {
        let count = measure(|| round(&mut origin, &mut receiver, id)).count_total;
        origin.observe_frame(&list);
        receiver.observe_frame(&list);
        let stats = [&origin_work, &receiver_work].map(|work| *work.0.lock().unwrap());
        assert_eq!(stats.map(|stats| stats.removed), [1, 1]);
        if id >= 3 {
            assert_eq!(count, 0, "round {id} allocated with {N} handles");
            visits = stats.map(|stats| stats.strict_tap_prune_visits);
        }
    }
    println!(
        "{N}-handle handoff with {unrelated} unrelated strict taps: warmed allocations=[0, 0], teardown visits={visits:?}"
    );
    visits
}
