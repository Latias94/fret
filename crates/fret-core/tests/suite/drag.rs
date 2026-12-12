use fret_core::behaviors::{Layer, LayerKind};
use fret_core::input::{
    CueSpec, CursorIcon, DragKindId, DragPayload, DropTarget, DropZone, DropZones, KeyCode,
    KeyStroke, PointerPhase,
};
use fret_core::{
    ActionId, ChangeSource, CueId, CueTrigger, EventKind, HapticKind, InputDeviceId, InputEvent,
    InputResponse, NodeId, NodeKind, NodeStyle, PhysicalSequenceId, PointerButton,
    PointerDispatchOptions, PointerFilter, PointerId, PointerSequenceKey, PseudoState, SeatId,
    UiAction, UiTree,
};
use fret_render::{Rect, TextureId, UvRect};

const KIND: DragKindId = DragKindId(7);
const POINTER: PointerId = PointerId::Pen(3);

fn payload() -> DragPayload {
    DragPayload {
        text: Some("Row".into()),
        ..DragPayload::new(KIND, 42)
    }
}

fn surface() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.pointer_filter = PointerFilter::IgnoreSelf;
        }),
    );
    (tree, root)
}

fn child(tree: &mut UiTree, parent: NodeId, x: f32) -> NodeId {
    let id = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(id)
        .and_then(|mut node| node.set_bounds(Rect::new(x, 0.0, 60.0, 90.0)))
        .unwrap();
    tree.append_child(parent, id).unwrap();
    id
}

fn fixture() -> (UiTree, NodeId, NodeId, NodeId) {
    let (mut tree, root) = surface();
    let source = child(&mut tree, root, 0.0);
    let target = child(&mut tree, root, 70.0);
    tree.set_drag_source(source, Some(payload()));
    tree.set_drop_target(
        target,
        Some(DropTarget {
            accepts: [KIND].into_iter().collect(),
            zones: DropZones::Vertical,
            allow_ui_descendant: false,
        }),
    );
    (tree, root, source, target)
}

fn start_keyed_drag(
    tree: &mut UiTree,
    root: NodeId,
    source: NodeId,
    key: PointerSequenceKey,
    seat: SeatId,
) {
    let gesture = tree
        .begin_pointer_sequence(root, seat, key, [10.0; 2], 1)
        .unwrap();
    tree.register_transfer_drag_candidate(gesture, source, 1, 6.0, false)
        .unwrap();
    assert!(tree.seal_pointer_sequence(gesture).is_empty());
    let _ = tree.advance_pointer_sequence(key, [20.0, 10.0], 2);
    assert!(tree.transfer_drag(key).is_some());
}

#[test]
fn concurrent_transfers_keep_hover_effect_and_recycling_keyed() {
    let (mut tree, root, source, first_target) = fixture();
    let second_target = child(&mut tree, root, 140.0);
    tree.set_drop_target(second_target, Some(DropTarget::new(KIND)));
    let key = |device| PointerSequenceKey {
        device: InputDeviceId(device),
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let (first, second) = (key(10), key(20));
    for (key, point) in [(first, [75.0, 5.0]), (second, [145.0, 5.0])] {
        start_keyed_drag(&mut tree, root, source, key, SeatId::PRIMARY);
        tree.reconcile_transfer_drag_over(root, key, point, Default::default());
    }
    let over = |tree: &UiTree| {
        tree.active_transfer_drags()
            .map(|transfer| {
                assert_eq!(transfer.surface, root);
                assert_eq!(transfer.session.source(), source);
                assert_eq!(
                    tree.gesture_arena().active_id(transfer.key),
                    Some(transfer.gesture_id)
                );
                (transfer.key, transfer.over.map(|hit| hit.0))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        over(&tree),
        [(first, Some(first_target)), (second, Some(second_target))]
    );
    assert!(tree.take_drag_session().is_none());
    assert!(tree.set_transfer_drag_effect_override(second, Some(fret_core::DragEffect::Copy)));
    assert_eq!(
        tree.transfer_drag(first).unwrap().payload().effect,
        fret_core::DragEffect::Move
    );
    assert_eq!(
        tree.transfer_drag(second).unwrap().payload().effect,
        fret_core::DragEffect::Copy
    );

    assert_eq!(
        tree.dispatch(
            root,
            InputEvent::PointerLeave { id: second.pointer },
            Default::default()
        )
        .verdict,
        fret_core::RoutingVerdict::PassToEngine
    );
    assert_eq!(
        over(&tree),
        [(first, Some(first_target)), (second, Some(second_target))]
    );
    let response = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerLeave { id: second.pointer },
        Default::default(),
        PointerDispatchOptions {
            device: Some(second.device),
            ..Default::default()
        },
    );
    assert_eq!(response.verdict, fret_core::RoutingVerdict::CleanupOnly);
    assert_eq!(over(&tree), [(first, Some(first_target)), (second, None)]);
    assert!(
        tree.pseudo_state(first_target)
            .contains(PseudoState::DRAG_OVER)
    );
    assert!(
        !tree
            .pseudo_state(second_target)
            .contains(PseudoState::DRAG_OVER)
    );
    tree.reconcile_transfer_drag_over(root, second, [145.0, 5.0], Default::default());
    assert!(
        tree.pseudo_state(second_target)
            .contains(PseudoState::DRAG_OVER)
    );
    tree.reset_interactive_subtrees([second_target]);
    assert_eq!(over(&tree), [(first, Some(first_target))]);
    assert!(
        tree.pseudo_state(first_target)
            .contains(PseudoState::DRAG_OVER)
    );
    assert!(
        !tree
            .pseudo_state(second_target)
            .contains(PseudoState::DRAG_OVER)
    );
    assert_eq!(
        tree.dispatch_transfer_drag(
            root,
            first,
            PointerPhase::Up(first.button),
            [75.0, 5.0],
            Default::default(),
        )
        .target,
        Some(first_target)
    );
}

#[test]
fn transfer_handoff_keeps_the_button_and_seat_and_checks_the_drop_rule_before_publication() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let (mut origin, root, source, _) = fixture();
    let (mut receiver, surface, _, target) = fixture();
    let seat = SeatId(3);
    let key = PointerSequenceKey {
        device: InputDeviceId(11),
        pointer: PointerId::Mouse,
        button: PointerButton::Secondary,
        sequence: PhysicalSequenceId(22),
    };
    origin.set_event_actions(source, &[(EventKind::DragEnd, ActionId(5))]);
    receiver.set_event_actions(target, &[(EventKind::Drop, ActionId(6))]);
    receiver.set_cue_capacity(8);
    receiver.set_cue(
        target,
        CueTrigger::Drop,
        Some(CueSpec {
            cue: CueId("drop".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );
    let allow = Arc::new(AtomicBool::new(true));
    let validate = allow.clone();
    let point = [76.0, 5.0];
    start_keyed_drag(&mut origin, root, source, key, seat);
    assert!(origin.set_transfer_drop_validator(
        key,
        Some(Arc::new(move |_, _, _, _, _| {
            validate.load(Ordering::Relaxed)
        }))
    ));
    let (handoff, session) = origin.take_transfer_drag(key).unwrap();
    assert_eq!(handoff.key(), key);
    assert_eq!(handoff.seat, seat);
    let mut wrong = handoff;
    wrong.button = PointerButton::Primary;
    let session = receiver
        .resume_transfer_drag(surface, wrong, session, point)
        .unwrap_err();
    receiver
        .resume_transfer_drag(surface, handoff, session, point)
        .unwrap();
    assert_eq!(receiver.transfer_drag(key).unwrap().seat(), seat);
    receiver.reconcile_transfer_drag_over(surface, key, point, Default::default());
    assert_eq!(
        receiver
            .active_transfer_drags()
            .next()
            .unwrap()
            .over
            .map(|hit| hit.0),
        Some(target)
    );
    assert!(
        !receiver
            .dispatch_transfer_drag(
                surface,
                key,
                PointerPhase::Up(wrong.button),
                point,
                Default::default()
            )
            .consumed
    );
    allow.store(false, Ordering::Relaxed);
    assert!(
        receiver
            .dispatch_transfer_drag(
                surface,
                key,
                PointerPhase::Up(key.button),
                point,
                Default::default()
            )
            .consumed
    );
    assert!(receiver.pending_actions().is_empty());
    assert!(receiver.drain_cues().next().is_none());
    assert!(matches!(
        origin.drain_actions().next(),
        Some(UiAction::DragCancel { .. })
    ));

    start_keyed_drag(&mut origin, root, source, key, seat);
    let (handoff, session) = origin.take_transfer_drag(key).unwrap();
    receiver
        .resume_transfer_drag(surface, handoff, session, point)
        .unwrap();
    let _ = receiver.dispatch_transfer_drag(
        surface,
        key,
        PointerPhase::Up(key.button),
        point,
        Default::default(),
    );
    assert!(
        matches!(receiver.pending_actions(), [UiAction::DragDrop { .. }, UiAction::Trigger { action: ActionId(6), seat: actual, .. }] if *actual == seat)
    );
    assert!(matches!(receiver.drain_cues().next(), Some(cue) if cue.seat == seat));
    assert!(
        matches!(origin.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::DragEnd { .. }, UiAction::Trigger { action: ActionId(5), seat: actual, .. }] if *actual == seat)
    );
}

#[test]
fn revoked_transfer_reconciles_without_receiver_input() {
    use fret_core::{WakeDemand, WakeReason};

    let (mut origin, root, source, _) = fixture();
    let (mut receiver, surface, _, target) = fixture();
    let other_surface = receiver.spawn(NodeKind::Box, NodeStyle::default());
    let key = PointerSequenceKey {
        device: InputDeviceId(1),
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let point = [76.0, 5.0];
    start_keyed_drag(&mut origin, root, source, key, SeatId(2));
    let (handoff, session) = origin.take_transfer_drag(key).unwrap();
    receiver
        .resume_transfer_drag(surface, handoff, session, point)
        .unwrap();
    receiver.reconcile_transfer_drag_over(surface, key, point, Default::default());
    assert!(
        receiver
            .pseudo_state(target)
            .contains(PseudoState::DRAG_OVER)
    );
    assert_eq!(receiver.layers().paint_order().count(), 1);
    assert!(!receiver.has_revoked_transfer_drags());

    origin.set_drag_source(source, Some(DragPayload::new(KIND, 99)));
    assert_eq!(receiver.active_transfer_drags().count(), 0);
    assert!(receiver.has_revoked_transfer_drags());
    let now = 1000;
    assert_eq!(
        receiver.surface_wake_demand(surface, now).demand,
        WakeDemand::OneShotDeadline { deadline_ns: now }
    );
    assert_eq!(
        receiver.surface_wake_demand(other_surface, now).demand,
        WakeDemand::Parked
    );
    assert!(
        receiver
            .surface_wake_snapshot(surface, now)
            .unwrap()
            .sources
            .iter()
            .any(|source| { source.reason == WakeReason::TransferRevocation })
    );
    assert!(!origin.has_pending_drag_events());
    assert!(receiver.reconcile_revoked_transfer_drags());
    assert!(!receiver.has_revoked_transfer_drags());
    assert_eq!(
        receiver.surface_wake_demand(surface, now).demand,
        WakeDemand::Parked
    );
    assert!(!receiver.reconcile_revoked_transfer_drags());
    assert!(receiver.gesture_arena().active_id(key).is_none());
    assert!(receiver.transfer_drag(key).is_none());
    assert_eq!(receiver.layers().paint_order().count(), 0);
    assert!(
        !receiver
            .pseudo_state(target)
            .contains(PseudoState::DRAG_OVER)
    );
    assert!(receiver.pending_actions().is_empty());
    let mut actions = origin.drain_actions();
    let action = actions.next().unwrap();
    assert!(matches!(action, UiAction::DragCancel { .. }));
    assert_eq!(action.transfer_identity(), Some(handoff.identity()));
    assert!(actions.next().is_none());
}

#[test]
fn identical_payloads_keep_each_devices_terminal_identity() {
    let (mut origin, root, source, _) = fixture();
    let (mut receiver, surface, _, target) = fixture();
    let key = |device| PointerSequenceKey {
        device: InputDeviceId(device),
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let (first, second) = (key(1), key(2));
    let point = [76.0, 5.0];
    let [first_identity, second_identity] = [first, second].map(|key| {
        start_keyed_drag(&mut origin, root, source, key, SeatId(7));
        let (handoff, session) = origin.take_transfer_drag(key).unwrap();
        assert_eq!(handoff.identity(), session.identity());
        assert_eq!(session.payload(), &payload());
        receiver
            .resume_transfer_drag(surface, handoff, session, point)
            .unwrap();
        handoff.identity()
    });
    assert_ne!(first_identity, second_identity);

    assert!(
        receiver
            .dispatch_transfer_drag(
                surface,
                second,
                PointerPhase::Up(second.button),
                point,
                Default::default(),
            )
            .consumed
    );
    let (handoff, session) = receiver.take_transfer_drag(first).unwrap();
    assert_eq!(handoff.identity(), first_identity);
    let receipt = receiver
        .capture_transfer_drop_destination(surface, target, DropZone::Inside, second_identity)
        .unwrap();
    assert_eq!(receipt.transfer_identity(), Some(second_identity));
    session.complete(receipt);

    let [drop] = receiver.pending_actions() else {
        panic!("one delivered drop expected")
    };
    assert!(matches!(drop, UiAction::DragDrop { source: None, .. }));
    assert_eq!(drop.transfer_identity(), Some(second_identity));
    let mut terminal = origin.drain_actions();
    let end = terminal.next().unwrap();
    let cancel = terminal.next().unwrap();
    assert!(matches!(&end, UiAction::DragEnd { payload: received, .. } if *received == payload()));
    assert!(
        matches!(&cancel, UiAction::DragCancel { payload: received, .. } if *received == payload())
    );
    assert_eq!(end.transfer_identity(), Some(second_identity));
    assert_eq!(cancel.transfer_identity(), Some(first_identity));
    assert!(terminal.next().is_none());
}

#[test]
fn custom_drag_preview_transfers_with_session_and_keeps_drop_target_hittable() {
    let (mut owner, root, source, _) = fixture();
    assert!(
        owner.set_drag_preview(
            source,
            Some(
                fret_core::DragPreview::node(
                    Some(NodeKind::Text("Ghost".into())),
                    NodeStyle::default().with(|style| {
                        style.width = fret_core::layout::Length::Px(28.0);
                        style.height = fret_core::layout::Length::Px(12.0);
                    }),
                )
                .with_offset([-4.0, -3.0])
            )
        )
    );
    down(&mut owner, root);
    assert!(motion(&mut owner, root, 18.0, 12.0).consumed);
    let session = owner.take_drag_session().unwrap();
    let (mut receiver, root, _, target) = fixture();
    receiver
        .resume_drag_session(root, session, [75.0, 5.0])
        .unwrap();
    let preview = receiver.layers().paint_order().next().unwrap().root;
    assert_eq!(
        receiver.kind(preview),
        Some(&NodeKind::Text("Ghost".into()))
    );
    assert_eq!(
        receiver.visual_bounds(preview),
        Some(Rect::new(71.0, 2.0, 28.0, 12.0))
    );
    assert_eq!(receiver.hit_test(root, [75.0, 5.0]), Some(target));
    assert_eq!(motion(&mut receiver, root, 80.0, 8.0).target, Some(target));
    assert_eq!(
        receiver.visual_bounds(preview),
        Some(Rect::new(76.0, 5.0, 28.0, 12.0))
    );
    assert!(up(&mut receiver, root, 80.0, 8.0, PointerButton::Primary).consumed);
    assert!(receiver.kind(preview).is_none());
}

fn down(tree: &mut UiTree, root: NodeId) {
    assert!(
        tree.dispatch(
            root,
            InputEvent::PointerDown {
                id: POINTER,
                button: PointerButton::Primary,
                point: [5.0, 5.0]
            },
            Default::default()
        )
        .consumed
    );
}

fn motion(tree: &mut UiTree, root: NodeId, x: f32, y: f32) -> InputResponse {
    tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: POINTER,
            delta: [1.0, 0.0],
            point: [x, y],
        },
        Default::default(),
    )
}

fn up(tree: &mut UiTree, root: NodeId, x: f32, y: f32, button: PointerButton) -> InputResponse {
    tree.dispatch(
        root,
        InputEvent::PointerUp {
            id: POINTER,
            button,
            point: [x, y],
        },
        Default::default(),
    )
}

fn preview(tree: &UiTree) -> NodeId {
    let layer = tree.layers().paint_order().last().unwrap();
    assert_eq!(layer.kind, LayerKind::Persistent);
    assert_eq!(
        tree.style(layer.root).unwrap().pointer_filter,
        PointerFilter::IgnoreTree
    );
    layer.root
}

#[test]
fn unrelated_surface_input_does_not_disrupt_a_drag_or_capture() {
    let (mut tree, root, source, target) = fixture();
    let other = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other_item = child(&mut tree, other, 0.0);
    down(&mut tree, root);
    assert_eq!(motion(&mut tree, root, 80.0, 5.0).target, Some(target));
    assert!(tree.pseudo_state(source).contains(PseudoState::HOVERED));
    assert!(!tree.pseudo_state(target).contains(PseudoState::HOVERED));
    tree.reconcile_pointer_hover(root);
    assert_eq!(tree.drag_over(), Some((target, DropZone::Before)));
    assert!(tree.pseudo_state(source).contains(PseudoState::HOVERED));
    assert!(!tree.pseudo_state(target).contains(PseudoState::HOVERED));

    let spec = fret_core::input::PointerCapture {
        id: PointerId::Mouse,
        target: other_item,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(spec));
    let _ = tree.dispatch(other, InputEvent::WindowFocus(false), Default::default());
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(tree.drag_session().is_some());
    assert_eq!(
        motion(&mut tree, other, 12.0, 5.0),
        InputResponse::default()
    );
    assert!(tree.drag_session().is_some());
    assert!(up(&mut tree, root, 80.0, 5.0, PointerButton::Primary).consumed);
    assert!(
        matches!(tree.pending_actions(), [UiAction::DragDrop { source: Some(from), target: to, .. }, UiAction::DragEnd { .. }] if *from == source && *to == target)
    );
}

#[test]
fn pointer_drag_routes_through_the_preview_and_emits_a_reparent_command() {
    let (mut tree, root, source, target) = fixture();
    tree.set_cue_capacity(128);
    let label = child(&mut tree, target, 70.0);
    tree.set_click_action(source, Some(ActionId(1)));
    tree.set_click_action(label, Some(ActionId(2)));
    for (node, trigger, sound) in [
        (source, CueTrigger::DragStart, "pick"),
        (target, CueTrigger::Drop, "place"),
    ] {
        tree.set_cue(
            node,
            trigger,
            Some(CueSpec {
                cue: CueId(sound.into()),
                haptic: Default::default(),
                param: None,
            }),
        );
    }
    down(&mut tree, root);
    motion(&mut tree, root, 9.0, 5.0);
    assert!(tree.drag_session().is_none());
    up(&mut tree, root, 9.0, 5.0, PointerButton::Primary);
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            payload: None,
            source: actual,
            action: ActionId(1),
            source_kind: ChangeSource::Pen,
            ..
        }] if *actual == source
    ));
    assert!(tree.drain_cues().next().is_none());

    tree.set_drop_target(
        label,
        Some(DropTarget {
            accepts: [DragKindId(99)].into_iter().collect(),
            zones: DropZones::Inside,
            allow_ui_descendant: false,
        }),
    );
    down(&mut tree, root);
    let moved = motion(&mut tree, root, 75.0, 5.0);
    assert_eq!(
        (moved.consumed, tree.cursor_icon(POINTER), moved.target),
        (true, CursorIcon::Grabbing, Some(target))
    );
    let preview = preview(&tree);
    assert_eq!(tree.kind(preview), Some(&NodeKind::Text("Row".into())));
    assert_eq!(tree.hit_test(root, [85.0, 15.0]), Some(label));
    assert_eq!(tree.drag_over(), Some((target, DropZone::Before)));
    assert!(tree.pseudo_state(target).contains(PseudoState::DRAG_OVER));
    assert!(tree.pointer_capture(POINTER).is_none());
    assert!(!tree.pseudo_state(source).contains(PseudoState::ACTIVE));

    motion(&mut tree, root, 75.0, 45.0);
    assert_eq!(tree.drag_over(), Some((target, DropZone::Inside)));
    up(&mut tree, root, 75.0, 45.0, PointerButton::Secondary);
    assert!(tree.drag_session().is_some());
    let released = up(&mut tree, root, 75.0, 85.0, PointerButton::Primary);
    assert_eq!((released.consumed, released.target), (true, Some(target)));
    let actions: Vec<_> = tree.drain_actions().collect();
    let surface = tree.surface_origin(root);
    let destination = tree
        .capture_drop_destination(root, target, DropZone::After)
        .unwrap()
        .destination();
    assert_eq!(
        actions,
        [
            UiAction::DragDrop {
                source: Some(source),
                target,
                payload: payload(),
                zone: DropZone::After,
                source_kind: ChangeSource::Pen,
                surface,
            },
            UiAction::DragEnd {
                source,
                payload: payload(),
                destination,
                source_kind: ChangeSource::Pen,
                surface,
            }
        ]
    );
    let cues = tree.drain_cues().collect::<Vec<_>>();
    assert_eq!(
        cues.iter()
            .map(|cue| (cue.source, cue.trigger, cue.seat, cue.screen_pos))
            .collect::<Vec<_>>(),
        [
            (source, CueTrigger::DragStart, SeatId::PRIMARY, [75.0, 5.0]),
            (target, CueTrigger::Drop, SeatId::PRIMARY, [75.0, 85.0]),
        ]
    );
    tree.append_child(target, source).unwrap();
    assert_eq!(tree.parent(source), Some(target));
    assert!(tree.drag_session().is_none() && tree.kind(preview).is_none());
    assert!(!tree.pseudo_state(target).contains(PseudoState::DRAG_OVER));
}

#[test]
fn cancel_events_remove_drag_state_and_consume_the_release() {
    for event in [
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Escape,
                modifiers: Default::default(),
            },
            repeat: false,
        },
        InputEvent::PointerCancel { id: POINTER },
        InputEvent::WindowFocus(false),
    ] {
        let (mut tree, root, source, target) = fixture();
        down(&mut tree, root);
        motion(&mut tree, root, 75.0, 5.0);
        let preview = preview(&tree);
        assert!(tree.dispatch(root, event, Default::default()).consumed);
        assert!(tree.drag_session().is_none() && tree.kind(preview).is_none());
        assert_eq!(tree.drag_over(), None);
        assert!(!tree.pseudo_state(target).contains(PseudoState::DRAG_OVER));
        let released = up(&mut tree, root, 500.0, 500.0, PointerButton::Primary);
        assert!(released.consumed && released.target.is_none());
        assert_cancel(&mut tree, root, source);
    }
}

#[test]
fn transferred_drag_accepts_a_target_with_the_same_node_id() {
    let (mut origin, root, source, hovered) = fixture();
    let (mut receiver, destination) = surface();
    let target = child(&mut receiver, destination, 70.0);
    assert_eq!(source, target);
    let drop = DropTarget {
        accepts: [DragKindId(99), KIND].into_iter().collect(),
        zones: DropZones::Inside,
        allow_ui_descendant: false,
    };
    origin.set_drop_target(source, Some(drop.clone()));
    receiver.set_drop_target(target, Some(drop));

    down(&mut origin, root);
    motion(&mut origin, root, 15.0, 5.0);
    assert_eq!(origin.drag_over(), None);
    motion(&mut origin, root, 75.0, 5.0);
    assert_eq!(origin.drag_over(), Some((hovered, DropZone::Before)));
    let old_preview = preview(&origin);
    let session = origin.take_drag_session().unwrap();
    assert_eq!(session.pointer(), POINTER);
    assert_eq!(session.payload(), &payload());
    assert!(origin.kind(old_preview).is_none());
    assert!(origin.drag_session().is_none() && origin.drag_over().is_none());
    assert!(
        !origin
            .pseudo_state(hovered)
            .contains(PseudoState::DRAG_OVER)
    );

    receiver
        .resume_drag_session(destination, session, [75.0, 5.0])
        .unwrap();
    let new_preview = preview(&receiver);
    let moved = motion(&mut receiver, destination, 75.0, 5.0);
    assert_eq!(moved.target, Some(target));
    assert_eq!(receiver.drag_over(), Some((target, DropZone::Inside)));
    assert!(
        up(
            &mut receiver,
            destination,
            75.0,
            5.0,
            PointerButton::Primary
        )
        .consumed
    );
    assert!(receiver.kind(new_preview).is_none());
    assert_eq!(
        receiver.drain_actions().collect::<Vec<_>>(),
        [UiAction::DragDrop {
            source: None,
            target,
            payload: payload(),
            zone: DropZone::Inside,
            source_kind: ChangeSource::Pen,
            surface: receiver.surface_origin(destination),
        }]
    );
    assert_eq!(motion(&mut origin, root, 75.0, 5.0).target, Some(hovered));
    assert!(origin.pseudo_state(hovered).contains(PseudoState::HOVERED));
    assert!(up(&mut origin, root, 500.0, 500.0, PointerButton::Primary).consumed);
    let surface = origin.surface_origin(root);
    let destination = receiver
        .capture_drop_destination(destination, target, DropZone::Inside)
        .unwrap()
        .destination();
    assert_eq!(
        origin.drain_actions().collect::<Vec<_>>(),
        [UiAction::DragEnd {
            source,
            payload: payload(),
            destination,
            source_kind: ChangeSource::Pen,
            surface,
        }]
    );
}

#[test]
fn closing_an_attached_persistent_layer_can_remove_an_earlier_drag_preview() {
    let (mut tree, root, source, _) = fixture();
    down(&mut tree, root);
    motion(&mut tree, root, 15.0, 5.0);
    let ghost = preview(&tree);
    tree.open_layer(root, Layer::new(source, LayerKind::Persistent))
        .unwrap();
    tree.suspend_input(root);
    assert!(tree.drag_session().is_none());
    assert!(tree.kind(ghost).is_none());
    assert!(tree.layers().paint_order().next().is_none());
}

#[test]
fn suspending_or_detaching_a_drag_source_subtree_expires_its_transferred_session() {
    for detach in [false, true] {
        let (mut tree, root, source, _) = fixture();
        let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(branch)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 65.0, 90.0)))
            .unwrap();
        tree.append_child(root, branch).unwrap();
        tree.append_child(branch, source).unwrap();
        down(&mut tree, root);
        motion(&mut tree, root, 15.0, 5.0);
        let drag = tree.take_drag_session().unwrap();
        if detach {
            tree.detach_subtree(branch).unwrap();
        } else {
            tree.suspend_input(branch);
        }
        assert!(tree.kind(source).is_some());
        let (mut destination, target_root, _, _) = fixture();
        assert!(
            destination
                .resume_drag_session(target_root, drag, [75.0, 5.0])
                .is_err()
        );
        assert!(destination.drag_session().is_none());
    }
}

#[test]
fn an_interactive_viewport_does_not_start_its_panes_drag() {
    let (mut tree, root, pane, _) = fixture();
    let viewport = tree.spawn(
        NodeKind::viewport(Some(TextureId(1)), UvRect::FULL, true),
        NodeStyle::default(),
    );
    tree.append_child(pane, viewport).unwrap();
    tree.node_mut(viewport)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 60.0, 90.0)))
        .unwrap();
    down(&mut tree, root);
    assert!(tree.pointer_capture(POINTER).is_none());
    assert_eq!(
        motion(&mut tree, root, 20.0, 10.0).viewport_hit,
        Some((viewport, [20.0, 10.0]))
    );
    assert!(tree.drag_session().is_none());
    up(&mut tree, root, 20.0, 10.0, PointerButton::Primary);

    tree.set_drag_source(viewport, Some(payload()));
    down(&mut tree, root);
    motion(&mut tree, root, 20.0, 10.0);
    assert!(tree.drag_session().is_some());
}

#[test]
fn host_drop_veto_is_checked_on_hover_and_again_on_release() {
    let (mut tree, root, source, target) = fixture();
    down(&mut tree, root);
    let hover = InputEvent::PointerMove {
        id: POINTER,
        delta: [70.0, 30.0],
        point: [75.0, 35.0],
    };
    let deny = |_: &UiTree, from, to, _: &DragPayload, zone| {
        assert_eq!((from, to, zone), (Some(source), target, DropZone::Inside));
        false
    };
    let _ = tree.dispatch(
        root,
        hover.clone(),
        fret_core::DispatchOptions {
            drop_allowed: Some(&deny),
            ..Default::default()
        },
    );
    assert_eq!(tree.drag_over(), None);
    let _ = tree.dispatch(root, hover, Default::default());
    assert_eq!(tree.drag_over(), Some((target, DropZone::Inside)));
    let up = InputEvent::PointerUp {
        id: POINTER,
        button: PointerButton::Primary,
        point: [75.0, 35.0],
    };
    assert!(
        tree.dispatch(
            root,
            up,
            fret_core::DispatchOptions {
                drop_allowed: Some(&deny),
                ..Default::default()
            }
        )
        .consumed
    );
    assert_cancel(&mut tree, root, source);
}

#[test]
fn a_single_dispatch_honors_both_hit_shape_and_drop_policy() {
    use std::cell::Cell;

    let (mut tree, root, source, target) = fixture();
    down(&mut tree, root);
    let shape_open = Cell::new(false);
    let can_drop = Cell::new(false);
    let policy_calls = Cell::new(0);
    let hit_filter = |id, local| {
        if id == target {
            assert_eq!(local, [5.0, 35.0]);
            shape_open.get()
        } else {
            true
        }
    };
    let drop_allowed = |_: &UiTree, from, to, _: &DragPayload, zone| {
        assert_eq!((from, to, zone), (Some(source), target, DropZone::Inside));
        policy_calls.set(policy_calls.get() + 1);
        can_drop.get()
    };
    let options = fret_core::DispatchOptions {
        hit_filter: Some(&hit_filter),
        drop_allowed: Some(&drop_allowed),
    };
    let motion = PointerPhase::Move([70.0, 30.0]).at(POINTER, [75.0, 35.0]);
    let _ = tree.dispatch(root, motion.clone(), options);
    assert!(tree.drag_session().is_some());
    assert_eq!(tree.drag_over(), None);
    assert_eq!(policy_calls.get(), 0);

    shape_open.set(true);
    let _ = tree.dispatch(root, motion.clone(), options);
    assert_eq!(tree.drag_over(), None);
    assert!(policy_calls.get() > 0);

    can_drop.set(true);
    let _ = tree.dispatch(root, motion, options);
    assert_eq!(tree.drag_over(), Some((target, DropZone::Inside)));
    let release = PointerPhase::Up(PointerButton::Primary).at(POINTER, [75.0, 35.0]);
    assert!(tree.dispatch(root, release, options).consumed);
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::DragDrop { source: Some(from), target: to, .. }, UiAction::DragEnd { .. }] if *from == source && *to == target
    ));
}

#[test]
fn drop_routing_skips_disabled_children_but_respects_the_bubble_boundary() {
    for (disabled, stops, accepts) in [
        (true, false, true),
        (false, true, false),
        (true, true, true),
        (false, true, true),
    ] {
        let (mut tree, root, source, zone) = fixture();
        let label = child(&mut tree, zone, 70.0);
        tree.node_mut(label)
            .and_then(|mut node| node.edit_style(|style| style.stop_propagation = stops))
            .unwrap();
        tree.set_pseudo_state(label, PseudoState::DISABLED, disabled);
        if accepts {
            tree.set_drop_target(
                label,
                Some(DropTarget {
                    accepts: [KIND].into_iter().collect(),
                    zones: DropZones::Vertical,
                    allow_ui_descendant: false,
                }),
            );
        }
        assert_eq!(tree.hit_test(root, [80.0, 45.0]), Some(label));
        let expected = match (disabled, stops, accepts) {
            (true, false, _) => Some(zone),
            (false, true, true) => Some(label),
            _ => None,
        };
        down(&mut tree, root);
        assert_eq!(motion(&mut tree, root, 80.0, 45.0).target, expected);
        assert_eq!(tree.drag_over(), expected.map(|id| (id, DropZone::Inside)));
        let release = up(&mut tree, root, 80.0, 45.0, PointerButton::Primary);
        assert!(release.consumed);
        assert_eq!(release.target, expected);
        if let Some(target) = expected {
            assert!(matches!(
                tree.pending_actions(),
                [UiAction::DragDrop { target: actual, .. }, UiAction::DragEnd { .. }] if *actual == target
            ));
        } else {
            assert_cancel(&mut tree, root, source);
        }
    }
}

#[test]
fn removing_the_hovered_target_and_opening_a_modal_clears_drag_routing() {
    let (mut tree, root, source, target) = fixture();
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);
    let preview = preview(&tree);
    assert!(tree.remove_subtree(target));
    assert!(tree.drag_over().is_none() && tree.drag_session().is_some());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let released = up(&mut tree, root, 75.0, 5.0, PointerButton::Primary);
    assert!(released.consumed && released.target.is_none());
    assert!(tree.kind(preview).is_none() && tree.drag_session().is_none());
    assert_cancel(&mut tree, root, source);
}

#[test]
fn moving_a_drag_source_into_an_off_surface_container_cancels_the_drop() {
    let (mut tree, root, source, target) = fixture();
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);
    assert_eq!(tree.drag_over().map(|(id, _)| id), Some(target));
    let stash = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(stash, source).unwrap();
    assert!(tree.drag_session().is_none());
    assert!(tree.drag_over().is_none());
    let released = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Primary).at(POINTER, [75.0, 5.0]),
        Default::default(),
    );
    assert!(released.consumed);
    assert_cancel(&mut tree, root, source);
}

#[test]
fn secondary_press_cancels_drag_and_consumes_its_primary_release() {
    let (mut tree, root, source, _) = fixture();
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);
    let ghost = preview(&tree);
    let at = [75.0, 5.0];
    let secondary = PointerButton::Secondary;
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(secondary).at(POINTER, at),
            Default::default()
        )
        .consumed
    );
    assert!(tree.drag_session().is_none() && tree.drag_over().is_none());
    assert!(tree.kind(ghost).is_none());
    for button in [secondary, PointerButton::Primary] {
        assert!(
            tree.dispatch(
                root,
                PointerPhase::Up(button).at(POINTER, at),
                Default::default()
            )
            .consumed
        );
    }
    assert_cancel(&mut tree, root, source);
}

fn assert_cancel(tree: &mut UiTree, root: NodeId, source: NodeId) {
    let surface = tree.surface_origin(root);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::DragCancel {
            source,
            surface,
            payload: payload(),
            source_kind: ChangeSource::Pen,
        }]
    );
}

#[test]
fn modifiers_and_host_override_keep_ordered_handles_on_drop_and_end() {
    use fret_core::{DragEffect, Modifiers};

    let (mut tree, root, source, target) = fixture();
    assert_eq!(DragPayload::new(KIND, 42).effect, DragEffect::Move);
    let mut payload = DragPayload::with_handles(KIND, [u64::MAX, 8, 42]);
    payload.effect = DragEffect::Link;
    tree.set_drag_source(source, Some(payload));
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 35.0);
    let effect = |tree: &UiTree| tree.drag_session().unwrap().payload().effect;
    assert_eq!(effect(&tree), DragEffect::Link);
    tree.set_input_modifiers(Modifiers {
        ctrl: true,
        ..Default::default()
    });
    assert_eq!(effect(&tree), DragEffect::Copy);
    tree.set_input_modifiers(Modifiers {
        ctrl: true,
        alt: true,
        ..Default::default()
    });
    assert_eq!(effect(&tree), DragEffect::Link);
    let key = tree.drag_session().unwrap().pointer_sequence();
    assert!(tree.set_transfer_drag_effect_override(key, Some(DragEffect::Move)));
    assert_eq!(effect(&tree), DragEffect::Move);
    assert!(tree.set_transfer_drag_effect_override(key, None));
    assert_eq!(effect(&tree), DragEffect::Link);
    tree.set_input_modifiers(Modifiers {
        alt: true,
        ..Default::default()
    });
    up(&mut tree, root, 75.0, 35.0, PointerButton::Primary);
    assert!(matches!(tree.pending_actions(), [
        UiAction::DragDrop { target: hit, payload: dropped, .. },
        UiAction::DragEnd { source: from, payload: ended, .. },
    ] if *hit == target && *from == source && dropped == ended
        && dropped.handles.as_slice() == [u64::MAX, 8, 42] && dropped.effect == DragEffect::Copy));
}

#[test]
fn cross_surface_transfer_keeps_modifiers_until_explicitly_updated() {
    use fret_core::{DragEffect, Modifiers};

    for modifiers in [
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        Modifiers {
            alt: true,
            ..Default::default()
        },
        Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        },
    ] {
        let expected = if modifiers.ctrl && modifiers.alt {
            DragEffect::Link
        } else {
            DragEffect::Copy
        };
        let (mut origin, root, _, _) = fixture();
        origin.set_input_modifiers(modifiers);
        down(&mut origin, root);
        motion(&mut origin, root, 15.0, 5.0);
        let session = origin.take_drag_session().unwrap();
        assert_eq!(session.payload().effect, expected);

        let (mut receiver, receiving_root, _, _) = fixture();
        receiver
            .resume_drag_session(receiving_root, session, [75.0, 5.0])
            .unwrap();
        let effect = |tree: &UiTree| tree.drag_session().unwrap().payload().effect;
        assert_eq!(effect(&receiver), expected);
        let key = receiver.drag_session().unwrap().pointer_sequence();
        assert!(receiver.set_transfer_drag_effect_override(key, Some(DragEffect::Move)));
        assert!(receiver.set_transfer_drag_effect_override(key, None));
        assert_eq!(effect(&receiver), expected);
        receiver.set_input_modifiers(Modifiers::default());
        assert_eq!(effect(&receiver), DragEffect::Move);
    }
}

#[test]
fn descendant_opt_in_still_requires_host_drop_policy() {
    for (allow_ui_descendant, host_accepts) in [(false, true), (true, false), (true, true)] {
        let (mut tree, root, source, _) = fixture();
        let descendant = child(&mut tree, source, 20.0);
        tree.set_drop_target(
            descendant,
            Some(DropTarget {
                allow_ui_descendant,
                ..DropTarget::new(KIND)
            }),
        );
        let allowed = |_: &UiTree, from, target, _: &DragPayload, _| {
            assert_eq!((from, target), (Some(source), descendant));
            host_accepts
        };
        let opts = fret_core::DispatchOptions {
            drop_allowed: Some(&allowed),
            ..Default::default()
        };
        down(&mut tree, root);
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([20.0, 0.0]).at(POINTER, [25.0, 5.0]),
            opts,
        );
        let should_accept = allow_ui_descendant && host_accepts;
        assert_eq!(
            tree.drag_over(),
            should_accept.then_some((descendant, DropZone::Inside))
        );
        let _ = tree.dispatch(
            root,
            PointerPhase::Up(PointerButton::Primary).at(POINTER, [25.0, 5.0]),
            opts,
        );
        if should_accept {
            assert!(
                matches!(tree.pending_actions(), [UiAction::DragDrop { target, .. }, UiAction::DragEnd { .. }] if *target == descendant)
            );
        } else {
            assert_cancel(&mut tree, root, source);
        }
    }
}

#[test]
fn subtree_preview_paints_live_children_at_the_pointer_without_reparenting() {
    use fret_core::{
        DragPreview,
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Affine2d, Color, DrawCmd, DrawList};

    let (mut tree, root, source, target) = fixture();
    let item = child(&mut tree, source, 18.0);
    let first = Color::from_srgb8(20, 150, 230, 255);
    let second = Color::from_srgb8(230, 30, 10, 255);
    let set_color = |tree: &mut UiTree, color| {
        tree.node_mut(item)
            .and_then(|mut node| node.edit_style(|style| style.background = color))
            .unwrap();
    };
    set_color(&mut tree, first);
    let initial_count = tree.len();
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(source))));
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);
    assert_eq!(tree.len(), initial_count + 1);
    assert_eq!(tree.parent(item), Some(source));
    assert_eq!(tree.hit_test(root, [85.0, 15.0]), Some(target));

    let mut text = TextLayoutCache::default();
    let mut paint = PaintCache::default();
    let mut draws = DrawList::new();
    let check = |draws: &DrawList, color, translate| {
        let quads = draws
            .commands()
            .iter()
            .filter(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == color));
        assert_eq!(quads.count(), 2);
        let preview = draws.commands().last_chunk::<3>().unwrap();
        assert!(
            matches!(preview, [DrawCmd::PushTransform(transform), DrawCmd::SdfQuad { fill, .. }, DrawCmd::PopTransform]
            if *fill == color && draws.transform(*transform) == Some(&Affine2d::translation(translate).matrix()))
        );
    };
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draws);
    check(&draws, first, [83.0, 13.0]);
    set_color(&mut tree, second);
    motion(&mut tree, root, 85.0, 10.0);
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draws);
    check(&draws, second, [93.0, 18.0]);
    up(&mut tree, root, 85.0, 10.0, PointerButton::Primary);
    assert_eq!(tree.len(), initial_count);
}

#[test]
fn subtree_preview_preserves_redraw_child_size() {
    use fret_core::{
        DragPreview,
        behaviors::{Curve, TransitionSpec},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Affine2d, Color, DrawCmd, DrawList};

    let (mut tree, root, source, _) = fixture();
    let set =
        |tree: &mut UiTree, node, bounds| tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    set(&mut tree, source, Rect::new(0.0, 0.0, 50.0, 90.0));
    let item = child(&mut tree, source, 20.0);
    set(&mut tree, item, Rect::new(20.0, 0.0, 10.0, 12.0));
    tree.node_mut(item)
        .unwrap()
        .edit_style(|style| style.background = Color::WHITE)
        .unwrap();
    assert!(tree.set_screen_pixel_grid(root, 1.0, [0.0; 2]));
    tree.set_layout_transition(
        source,
        Some(TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        }),
    );
    set(&mut tree, source, Rect::new(0.0, 0.0, 100.0, 90.0));
    assert_eq!(tree.flip_state(source).unwrap().bounds.width, 50.0);
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(source))));
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);
    let mut out = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut out,
    );
    let mut stack = vec![Affine2d::IDENTITY];
    let mut boxes = Vec::new();
    for command in out.commands() {
        let world = *stack.last().unwrap();
        match *command {
            DrawCmd::PushTransform(id) => {
                let [x, y, _, t] = *out.transform(id).unwrap();
                stack.push(world.compose(Affine2d::from_cols(
                    [x[0], x[1]],
                    [y[0], y[1]],
                    [t[0], t[1]],
                )));
            }
            DrawCmd::PopTransform => {
                stack.pop();
            }
            DrawCmd::SdfQuad {
                fill: Color::WHITE,
                bounds,
                ..
            } => boxes.push(world.bounds(bounds)),
            _ => {}
        }
    }
    assert_eq!(boxes.len(), 2);
    assert_eq!(boxes[0].width, 10.0);
    assert_eq!(boxes[1].width, 10.0);
    assert_eq!(boxes[1].x - boxes[0].x, 83.0);
}

#[test]
fn subtree_preview_anchors_in_visual_space_and_falls_back_after_recycling() {
    use fret_core::{
        DragPreview, Transform2d,
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Affine2d, Color, DrawCmd, DrawList};

    let (mut tree, root, source, _) = fixture();
    let item = child(&mut tree, root, 140.0);
    let color = Color::from_srgb8(20, 150, 230, 255);
    let _ = tree
        .node_mut(item)
        .and_then(|mut node| {
            node.edit_style(|style| style.background = color)?;
            node.set_transform(Transform2d {
                translate: [7.0, 4.0],
                scale: [2.0, 1.0],
                ..Default::default()
            })
        })
        .unwrap();
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(item))));
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);

    let mut text = TextLayoutCache::default();
    let mut paint = PaintCache::new();
    let mut draws = DrawList::new();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draws);
    assert!(matches!(draws.commands().last_chunk::<3>(),
        Some([DrawCmd::PushTransform(transform), DrawCmd::SdfQuad { bounds, fill, .. }, DrawCmd::PopTransform])
        if *fill == color && draws.transform(*transform) == Some(&Affine2d::from_cols(
            [2.0, 0.0], [0.0, 1.0], [83.0 - 2.0 * bounds.x, 13.0 - bounds.y],
        ).matrix())
    ));

    tree.clear_dirty();
    let identity = tree.semantics_id(item);
    tree.rotate_semantic_ids(item);
    assert_ne!(tree.semantics_id(item), identity);
    assert!(!tree.has_dirty_visuals());
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draws);
    assert_eq!(
        draws
            .commands()
            .iter()
            .filter(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == color))
            .count(),
        2
    );

    assert!(tree.retire_occupant(item).is_some());
    assert!(tree.has_dirty_visuals());
    assert!(tree.kind(item).is_some());
    assert_eq!(
        tree.kind(preview(&tree)),
        Some(&NodeKind::Text("Row".into()))
    );
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut draws);
    assert_eq!(
        draws
            .commands()
            .iter()
            .filter(|cmd| { matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == color) })
            .count(),
        1
    );
}

#[test]
fn translucent_subtree_preview_isolates_overlapping_children() {
    use fret_core::{
        DragPreview,
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Affine2d, Color, DrawCmd, DrawList};

    let (mut tree, root) = surface();
    let color = Color::from_srgb8(20, 150, 230, 255);
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| style.opacity = 0.8)
        .unwrap();
    let decoy = child(&mut tree, root, 300.0);
    let decoy_paint = child(&mut tree, decoy, 310.0);
    tree.node_mut(decoy_paint)
        .unwrap()
        .edit_style(|style| style.background = color)
        .unwrap();
    let source = child(&mut tree, root, 0.0);
    tree.node_mut(source)
        .unwrap()
        .edit_style(|style| {
            style.opacity = 0.5;
            style.background = color;
        })
        .unwrap();
    let nested = child(&mut tree, source, 12.0);
    let visible = child(&mut tree, nested, 15.0);
    tree.node_mut(visible)
        .unwrap()
        .edit_style(|style| style.background = color)
        .unwrap();
    tree.set_drag_source(source, Some(payload()));
    assert!(tree.set_drag_preview(source, Some(DragPreview::subtree(source))));
    down(&mut tree, root);
    motion(&mut tree, root, 75.0, 5.0);

    let mut draws = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut TextLayoutCache::default(),
        &mut PaintCache::new(),
        1.0,
        &mut draws,
    );
    let preview = draws
        .commands()
        .iter()
        .position(|command| {
            matches!(command, DrawCmd::PushTransform(id) if draws.transform(*id)
            == Some(&Affine2d::translation([83.0, 13.0]).matrix()))
        })
        .unwrap();
    assert!(matches!(
        &draws.commands()[preview + 1..],
        [
            DrawCmd::PushLayer { opacity: 0.5, .. },
            DrawCmd::SdfQuad { opacity: 1.0, .. },
            DrawCmd::SdfQuad { opacity: 1.0, .. },
            DrawCmd::PopLayer,
            DrawCmd::PopTransform,
        ]
    ));
}

#[test]
fn dropping_an_unattached_session_delivers_one_cancellation_to_its_source() {
    let (mut origin, root, source, _) = fixture();
    down(&mut origin, root);
    motion(&mut origin, root, 75.0, 5.0);
    drop(origin.take_drag_session().unwrap());
    assert!(origin.has_pending_drag_events());
    assert_cancel(&mut origin, root, source);
    assert!(!origin.has_pending_drag_events());
    assert!(origin.drain_actions().next().is_none());
}

#[test]
fn a_queued_cross_tree_completion_cannot_finish_a_recycled_source() {
    let (mut origin, root, source, _) = fixture();
    let (mut receiver, destination, _, target) = fixture();
    down(&mut origin, root);
    motion(&mut origin, root, 75.0, 5.0);
    let session = origin.take_drag_session().unwrap();
    session.complete(
        receiver
            .capture_drop_destination(destination, target, DropZone::Inside)
            .unwrap(),
    );
    assert!(origin.has_pending_drag_events());
    origin.reset_interactive_subtrees([source]);
    origin.retire_occupant(source).unwrap();
    assert_cancel(&mut origin, root, source);
}

#[test]
fn rotating_external_source_ids_does_not_cancel_a_live_transfer_completion() {
    let (mut origin, root, source, _) = fixture();
    let (mut receiver, destination, _, target) = fixture();
    origin.set_event_actions(source, &[(EventKind::DragEnd, ActionId(5))]);
    down(&mut origin, root);
    motion(&mut origin, root, 75.0, 5.0);
    let session = origin.take_drag_session().unwrap();
    origin.rotate_semantic_ids(source);
    assert!(session.is_live());
    session.complete(
        receiver
            .capture_drop_destination(destination, target, DropZone::Inside)
            .unwrap(),
    );
    assert!(matches!(
        origin.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::DragEnd { source: node, .. }, UiAction::Trigger { action: ActionId(5), .. }] if *node == source
    ));
}

#[test]
fn deferred_drop_credentials_are_independent_from_semantic_ids_and_occupants() {
    let (mut tree, root, _, target) = fixture();
    let occupant = tree.occupant_id(target).unwrap();
    let receipt = tree
        .capture_drop_destination(root, target, DropZone::Inside)
        .unwrap();
    let destination = receipt.destination();
    tree.rotate_semantic_ids(target);
    let semantics_id = tree.semantics_id(target);
    assert!(receipt.is_live() && destination.is_valid_in(&tree));

    tree.invalidate_drop_destination(target);
    assert!(!receipt.is_live() && !destination.is_valid_in(&tree));
    assert!(occupant.is_live_in(&tree));
    assert_eq!(tree.semantics_id(target), semantics_id);
    let replacement = tree
        .capture_drop_destination(root, target, DropZone::Inside)
        .unwrap();
    assert!(!destination.is_valid_in(&tree));
    assert!(replacement.destination().is_valid_in(&tree));
}

#[test]
fn a_queued_cross_tree_completion_cancels_if_its_target_recycles() {
    let (mut origin, root, source, _) = fixture();
    let (mut receiver, receiver_root, _, target) = fixture();
    down(&mut origin, root);
    motion(&mut origin, root, 75.0, 5.0);
    receiver
        .resume_drag_session(
            receiver_root,
            origin.take_drag_session().unwrap(),
            [75.0, 5.0],
        )
        .unwrap();
    assert_eq!(
        up(
            &mut receiver,
            receiver_root,
            75.0,
            5.0,
            PointerButton::Primary
        )
        .target,
        Some(target)
    );
    assert!(origin.has_pending_drag_events());

    let identity = receiver.semantics_id(target);
    receiver.reset_interactive_subtrees([target]);
    receiver.retire_occupant(target).unwrap();
    assert!(receiver.kind(target).is_some());
    assert_ne!(receiver.semantics_id(target), identity);
    assert!(receiver.drain_actions().next().is_none());
    assert_cancel(&mut origin, root, source);
    assert!(origin.drain_actions().next().is_none());
}

#[test]
fn replacing_a_drag_source_registration_retires_its_transferred_session() {
    use fret_core::EventKind;

    let (mut origin, root, source, _) = fixture();
    down(&mut origin, root);
    motion(&mut origin, root, 75.0, 5.0);
    let session = origin.take_drag_session().unwrap();
    assert!(session.is_live());
    origin.set_drag_source(source, Some(payload()));
    origin.set_event_actions(source, &[(EventKind::DragCancel, ActionId(123))]);
    assert!(!session.is_live());
    drop(session);
    assert_cancel(&mut origin, root, source);
}

#[test]
fn touch_drag_requires_more_travel_and_uses_the_configured_slop() {
    use fret_core::input::GestureSlop;
    for (id, slop, starts_at_five) in [
        (PointerId::Mouse, None, true),
        (PointerId::Touch(1), None, false),
        (
            PointerId::Touch(2),
            Some(GestureSlop {
                mouse: 4.0,
                touch: 3.0,
            }),
            true,
        ),
    ] {
        let (mut tree, root, _, _) = fixture();
        if let Some(slop) = slop {
            tree.set_gesture_slop(slop);
        }
        let _ = tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(id, [5.0, 5.0]),
            Default::default(),
        );
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([5.0, 0.0]).at(id, [10.0, 5.0]),
            Default::default(),
        );
        assert_eq!(tree.drag_session().is_some(), starts_at_five);
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([4.0, 0.0]).at(id, [14.0, 5.0]),
            Default::default(),
        );
        assert!(tree.drag_session().is_some());
    }
}

#[test]
fn touch_drag_source_wins_against_ancestor_scroll() {
    use fret_core::layout::{LayoutPass, Length, Overflow, ViewportMetrics};
    let (mut tree, root) = surface();
    tree.node_mut(root)
        .and_then(|mut node| {
            node.edit_style(|style| {
                style.overflow_y = Overflow::Scroll;
                style.width = Length::Px(100.0);
                style.height = Length::Px(70.0);
            })
        })
        .unwrap();
    let source = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.height = Length::Px(200.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let icon = tree
        .spawn_child(
            source,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(65.0);
            }),
        )
        .unwrap();
    tree.set_drag_source(source, Some(payload()));
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 70.0])));
    assert_eq!(tree.hit_test(root, [15.0, 45.0]), Some(icon));
    let finger = PointerId::Touch(4);
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(finger, [15.0, 45.0]),
            Default::default()
        )
        .consumed
    );
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Move([0.0, -25.0]).at(finger, [15.0, 20.0]),
            Default::default()
        )
        .consumed
    );
    assert_eq!(
        tree.drag_session()
            .and_then(|drag| drag.payload().first_handle()),
        Some(42)
    );
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
}

#[test]
fn touch_scroll_wins_against_a_drag_source_above_the_scroll_container() {
    use fret_core::layout::{LayoutPass, Length, Overflow, ViewportMetrics};

    let (mut tree, root) = surface();
    let scroll = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(70.0);
                style.overflow_y = Overflow::Scroll;
            }),
        )
        .unwrap();
    let content = tree
        .spawn_child(
            scroll,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(200.0);
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    tree.set_drag_source(root, Some(payload()));
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 70.0])));
    let finger = PointerId::Touch(4);
    let press = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(finger, [15.0, 45.0]),
        Default::default(),
    );
    assert_eq!(press.target, Some(content));
    let motion = tree.dispatch(
        root,
        PointerPhase::Move([0.0, -25.0]).at(finger, [15.0, 20.0]),
        Default::default(),
    );
    assert_eq!(motion.target, Some(scroll));
    assert_eq!(tree.scroll_offset(scroll), [0.0, 25.0]);
    assert!(tree.drag_session().is_none());
}

#[test]
fn spring_load_requires_a_live_drag_and_delivers_once_per_dwell() {
    use fret_core::{SpringLoad, WakeDemand, WakeReason};
    use std::time::Duration;

    let (mut tree, root, source, target) = fixture();
    let config = SpringLoad {
        dwell: Duration::from_millis(25),
    };
    tree.set_spring_load(target, Some(config));
    let key = PointerSequenceKey {
        device: InputDeviceId(9),
        pointer: POINTER,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let over = [75.0, 5.0];
    let move_drag = |tree: &mut UiTree, point| {
        tree.dispatch_transfer_drag(
            root,
            key,
            PointerPhase::Move([0.0; 2]),
            point,
            Default::default(),
        )
    };
    let wake = |tree: &UiTree| {
        tree.surface_wake_snapshot(root, tree.frame_monotonic_ns())
            .unwrap()
            .sources
            .into_iter()
            .find(|source| source.reason == WakeReason::SpringLoad)
            .map(|source| source.demand)
    };
    let tick = |tree: &mut UiTree, ms: u64| {
        tree.sample_frame_time(ms * 1_000_000);
        let _ = tree.tick_animations(0.0);
    };

    let _ = tree.dispatch(
        root,
        PointerPhase::Move([10.0, 0.0]).at(POINTER, over),
        Default::default(),
    );
    tick(&mut tree, 50);
    assert_eq!(wake(&tree), None);
    assert_eq!(tree.take_spring_load(root), None);
    start_keyed_drag(&mut tree, root, source, key, SeatId::PRIMARY);
    let drag_id = tree.transfer_drag(key).unwrap().identity();
    let _ = move_drag(&mut tree, over);
    assert_eq!(
        wake(&tree),
        Some(WakeDemand::OneShotDeadline {
            deadline_ns: 75_000_000
        })
    );
    tick(&mut tree, 74);
    assert_eq!(tree.take_spring_load(root), None);
    tick(&mut tree, 75);
    let event = tree.take_spring_load(root).unwrap();
    assert_eq!(event.drag_id, drag_id);
    assert_eq!(event.target, tree.occupant_id(target).unwrap());
    assert_eq!(wake(&tree), None);
    let _ = move_drag(&mut tree, over);
    tick(&mut tree, 100);
    assert_eq!(tree.take_spring_load(root), None);

    let _ = move_drag(&mut tree, [65.0, 5.0]);
    let _ = move_drag(&mut tree, over);
    assert!(wake(&tree).is_some());
    let _ = move_drag(&mut tree, [65.0, 5.0]);
    assert_eq!(wake(&tree), None);
    tick(&mut tree, 150);
    assert_eq!(tree.take_spring_load(root), None);

    let _ = move_drag(&mut tree, over);
    tick(&mut tree, 175);
    let _ = tree.retire_occupant(target);
    assert_eq!(tree.take_spring_load(root), None);
    let _ = move_drag(&mut tree, over);
    assert!(wake(&tree).is_some());
    let _ = tree.dispatch_transfer_drag(
        root,
        key,
        PointerPhase::Up(key.button),
        over,
        Default::default(),
    );
    assert_eq!(wake(&tree), None);
    tick(&mut tree, 225);
    assert_eq!(tree.take_spring_load(root), None);

    start_keyed_drag(&mut tree, root, source, key, SeatId::PRIMARY);
    let _ = move_drag(&mut tree, over);
    tick(&mut tree, 250);
    let _ = tree.cancel_pointer_sequence(key);
    assert_eq!(wake(&tree), None);
    assert_eq!(tree.take_spring_load(root), None);
}
