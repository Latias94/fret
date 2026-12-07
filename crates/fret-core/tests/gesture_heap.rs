use allocation_counter::measure;
use fret_core::{
    InputDeviceId, NodeId, NodeKind, NodeStyle, PhysicalSequenceId, PointerButton, PointerId,
    PointerSequenceKey, SeatId, UiAction, UiTree,
    input::{DragKindId, DragPayload, DropTarget, PointerPhase},
};
use fret_render::Rect;

const TRANSFER_KIND: DragKindId = DragKindId(21);

fn surface() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    (tree, root)
}

#[test]
fn warmed_cross_tree_transfer_does_not_allocate_for_inline_or_shared_handles() {
    for handles in [&[11, 22, 33][..], &[1, 2, 3, 4, 5, 6][..]] {
        assert_transfer_allocation_budget(handles);
    }
}

fn assert_transfer_allocation_budget(handles: &[u64]) {
    let (mut origin, source) = surface();
    origin.set_drag_source(
        source,
        Some(DragPayload::with_handles(
            TRANSFER_KIND,
            handles.iter().copied(),
        )),
    );
    let (mut receiver, target) = surface();
    receiver.set_drop_target(target, Some(DropTarget::new(TRANSFER_KIND)));
    let spilled = handles.len() > 4;
    let mut round = |serial| {
        let key = PointerSequenceKey {
            device: InputDeviceId(1),
            pointer: PointerId::Touch(5),
            button: PointerButton::Primary,
            sequence: PhysicalSequenceId(serial),
        };
        let id = origin
            .begin_pointer_sequence(source, SeatId::PRIMARY, key, [10.0; 2], 1)
            .unwrap();
        origin
            .register_transfer_drag_candidate(id, source, 0, 6.0, false)
            .unwrap();
        assert!(origin.seal_pointer_sequence(id).is_empty());
        assert!(
            !origin
                .advance_pointer_sequence(key, [20.0, 10.0], 2)
                .is_empty()
        );
        let (handoff, drag) = origin.take_transfer_drag(key).unwrap();
        assert_eq!(drag.payload().handles.spilled(), spilled);
        receiver
            .resume_transfer_drag(target, handoff, drag, [15.0; 2])
            .unwrap();
        for phase in [PointerPhase::Move([1.0; 2]), PointerPhase::Up(key.button)] {
            assert_eq!(
                receiver
                    .dispatch_transfer_drag(target, key, phase, [16.0; 2], Default::default())
                    .target,
                Some(target)
            );
        }
        assert!(
            matches!(receiver.drain_actions().next(), Some(UiAction::DragDrop { payload, .. })
            if payload.handles.as_slice() == handles && payload.handles.spilled() == spilled)
        );
        assert!(
            matches!(origin.drain_actions().next(), Some(UiAction::DragEnd { payload, .. })
            if payload.handles.as_slice() == handles && payload.handles.spilled() == spilled)
        );
    };
    round(0);
    round(1);
    let measured = measure(|| {
        round(2);
        round(3);
    });
    println!(
        "{} handles: {} warmed allocations",
        handles.len(),
        measured.count_total
    );
    assert_eq!(measured.count_total, 0, "{measured:?}");
}
