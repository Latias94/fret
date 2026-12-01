use fret_core::behaviors::{Layer, LayerKind};
use fret_core::input::{
    CueSpec, CursorIcon, DragKindId, DragPayload, DropTarget, DropZone, DropZones, KeyCode,
    KeyStroke, PointerPhase,
};
use fret_core::{
    ActionId, ChangeSource, CueId, CueTrigger, InputEvent, InputResponse, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerFilter, PointerId, PseudoState, SeatId, UiAction, UiTree,
};
use fret_render::{Rect, TextureId, UvRect};

const KIND: DragKindId = DragKindId(7);
const POINTER: PointerId = PointerId::Pen(3);

fn payload() -> DragPayload {
    DragPayload {
        kind: KIND,
        handle: 42,
        text: Some("Row".into()),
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
        }),
    );
    (tree, root, source, target)
}

#[test]
fn custom_drag_preview_transfers_with_session_and_keeps_drop_target_hittable() {
    let (mut owner, root, source, _) = fixture();
    assert!(owner.set_drag_preview(
        source,
        Some(fret_core::DragPreview {
            kind: Some(NodeKind::Text("Ghost".into())),
            offset: [-4.0, -3.0],
            style: NodeStyle::default().with(|style| {
                style.width = fret_core::layout::Length::Px(28.0);
                style.height = fret_core::layout::Length::Px(12.0);
            }),
        })
    ));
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
        matches!(tree.pending_actions(), [UiAction::DragDrop { source: Some(from), target: to, .. }] if *from == source && *to == target)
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
    assert_eq!(
        actions,
        [UiAction::DragDrop {
            source: Some(source),
            target,
            payload: payload(),
            zone: DropZone::After,
            source_kind: ChangeSource::Pen,
            surface: tree.surface_origin(root),
        }]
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
        let (mut tree, root, _, target) = fixture();
        down(&mut tree, root);
        motion(&mut tree, root, 75.0, 5.0);
        let preview = preview(&tree);
        assert!(tree.dispatch(root, event, Default::default()).consumed);
        assert!(tree.drag_session().is_none() && tree.kind(preview).is_none());
        assert_eq!(tree.drag_over(), None);
        assert!(!tree.pseudo_state(target).contains(PseudoState::DRAG_OVER));
        let released = up(&mut tree, root, 500.0, 500.0, PointerButton::Primary);
        assert!(released.consumed && released.target.is_none());
        assert!(tree.drain_actions().next().is_none());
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
    assert!(origin.drain_actions().next().is_none());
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
        NodeKind::Viewport {
            texture: Some(TextureId(1)),
            uv: UvRect::FULL,
            interactive: true,
        },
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
    assert!(tree.drain_actions().next().is_none());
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
        [UiAction::DragDrop { source: Some(from), target: to, .. }] if *from == source && *to == target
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
        let (mut tree, root, _, zone) = fixture();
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
                [UiAction::DragDrop { target: actual, .. }] if *actual == target
            ));
        } else {
            assert!(tree.pending_actions().is_empty());
        }
    }
}

#[test]
fn removing_the_hovered_target_and_opening_a_modal_clears_drag_routing() {
    let (mut tree, root, _, target) = fixture();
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
    assert!(tree.drain_actions().next().is_none());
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
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn secondary_press_cancels_drag_and_consumes_its_primary_release() {
    let (mut tree, root, _, _) = fixture();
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
    assert!(tree.pending_actions().is_empty());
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
        tree.drag_session().map(|drag| drag.payload().handle),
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
