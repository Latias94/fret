use fret_core::behaviors::{
    ControllerGlyphFamily, FocusRecovery, FocusScope, Layer, LayerKind, NavNeighbors, NavTarget,
    NavTrap,
};
use fret_core::input::{CueSpec, PointerCapture, PointerPhase};
use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, CueId, CueTrigger, EventKind, HapticKind,
    InputDeviceId, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
};
use fret_render::Rect;

const P1: SeatId = SeatId::PRIMARY;
const P2: SeatId = SeatId(1);

#[test]
fn pointer_traps_follow_the_device_seat_and_modal_shields_apply_to_both() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0))
        .unwrap();
    let scope = child(&mut tree, root, 0.0);
    let outside = child(&mut tree, root, 60.0);
    tree.set_focus_scope(
        scope,
        Some(FocusScope {
            trap_pointer: true,
            ..Default::default()
        }),
    );
    tree.set_click_action(outside, Some(ActionId(11)));
    let devices = [InputDeviceId(1), InputDeviceId(2)];
    for (device, seat) in devices.into_iter().zip([P1, P2]) {
        tree.set_pointer_device_seat(device, seat);
    }
    let click = |tree: &mut UiTree, device| {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let _ = tree.dispatch_with_pointer_options(
                root,
                phase.at(PointerId::Mouse, [65.0, 5.0]),
                Default::default(),
                fret_core::PointerDispatchOptions {
                    device: Some(device),
                    ..Default::default()
                },
            );
        }
    };
    for (trapped, free) in [(P1, P2), (P2, P1)] {
        assert!(tree.set_focus_for_seat(root, trapped, scope));
        assert!(tree.set_focus_for_seat(root, free, outside));
        click(&mut tree, devices[trapped.0 as usize]);
        assert!(tree.pending_actions().is_empty());
        assert_eq!(tree.focused_for_seat(trapped), Some(scope));
        click(&mut tree, devices[free.0 as usize]);
        assert!(matches!(
            tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::Trigger { source, action: ActionId(11), seat, .. }]
                if *source == outside && *seat == free
        ));
    }

    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| layer.dismiss_on_backdrop = false),
    )
    .unwrap();
    for device in devices {
        click(&mut tree, device);
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn a_secondary_pointer_blurs_only_its_own_focus() {
    for point in [[50.0, 20.0], [110.0, 20.0]] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0))
            .unwrap();
        let first = child(&mut tree, root, 0.0);
        let second = child(&mut tree, root, 10.0);
        let device = InputDeviceId(2);
        tree.set_pointer_device_seat(device, P2);
        assert!(tree.set_focus_for_seat(root, P1, first));
        assert!(tree.set_focus_for_seat(root, P2, second));
        let _ = tree.dispatch_with_pointer_options(
            root,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point,
            },
            Default::default(),
            fret_core::input::PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
        assert_eq!(tree.focused_for_seat(P1), Some(first));
        assert_eq!(tree.focused_for_seat(P2), None);
    }
}

fn child(tree: &mut UiTree, root: NodeId, x: f32) -> NodeId {
    let node = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        )
        .unwrap();
    tree.node_mut(node)
        .and_then(|mut node| node.set_bounds(Rect::new(x, 0.0, 10.0, 10.0)))
        .unwrap();
    node
}

fn navigate(seat: SeatId, direction: NavDirection) -> InputEvent {
    InputEvent::Navigate {
        seat,
        direction,
        device: ActiveInputDevice::Gamepad,
    }
}

fn confirm(seat: SeatId) -> InputEvent {
    InputEvent::Confirm {
        seat,
        device: ActiveInputDevice::Gamepad,
    }
}

#[test]
fn gamepad_navigation_confirmation_and_cancel_publish_ordered_cues_and_engagement() {
    let mut tree = UiTree::new();
    tree.set_cue_capacity(16);
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 120.0, 60.0))
        .unwrap();
    let start = child(&mut tree, root, 0.0);
    let next = child(&mut tree, root, 60.0);
    let seat = SeatId(12);
    assert!(tree.set_focus_for_seat(root, seat, start));
    tree.set_click_action(next, Some(ActionId(91)));
    for trigger in [
        CueTrigger::Navigate,
        CueTrigger::Confirm,
        CueTrigger::Cancel,
    ] {
        set_cue(&mut tree, next, trigger);
    }
    assert!(
        tree.dispatch(
            root,
            navigate(seat, NavDirection::Right),
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.focused_for_seat(seat), Some(next));
    assert!(
        tree.dispatch(root, confirm(seat), Default::default())
            .consumed
    );
    assert!(tree.gamepad_engaged_for_seat(seat));
    assert!(tree.pseudo_state(next).contains(PseudoState::ENGAGED));
    assert!(
        tree.dispatch(root, cancel(seat), Default::default())
            .consumed
    );
    assert!(!tree.gamepad_engaged_for_seat(seat));
    assert!(!tree.pseudo_state(next).contains(PseudoState::ENGAGED));
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { action: ActionId(91), seat: actual, .. }] if *actual == seat)
    );
    let cues = tree
        .drain_cues()
        .map(|cue| (cue.seat, cue.trigger, cue.param))
        .collect::<Vec<_>>();
    assert_eq!(
        cues,
        [
            (seat, CueTrigger::Navigate, Some(0.75)),
            (seat, CueTrigger::Confirm, Some(0.75)),
            (seat, CueTrigger::Cancel, Some(0.75)),
        ]
    );
}

fn cancel(seat: SeatId) -> InputEvent {
    InputEvent::Cancel {
        seat,
        device: ActiveInputDevice::Gamepad,
    }
}

fn set_cue(tree: &mut UiTree, node: NodeId, trigger: CueTrigger) {
    tree.set_cue(
        node,
        trigger,
        Some(CueSpec {
            cue: CueId(format!("gamepad/{trigger:?}").into()),
            haptic: HapticKind::Medium,
            param: Some(0.75),
        }),
    );
}

#[test]
fn explicit_keys_resolve_inside_the_originating_focus_scope() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let left = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let right = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for scope in [left, right] {
        tree.set_focus_scope(scope, Some(FocusScope::default()));
    }
    let other = child(&mut tree, right, 20.0);
    let from = child(&mut tree, left, 0.0);
    let local = child(&mut tree, left, 50.0);
    for node in [other, local] {
        tree.node_mut(node).unwrap().set_key("next").unwrap();
    }
    tree.set_nav_neighbors(
        from,
        Some(NavNeighbors {
            right: NavTarget::Key("next".into()),
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_for_seat(root, P2, from));

    assert_eq!(
        tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default())
            .target,
        Some(local)
    );
}

#[test]
fn explicit_links_respect_nested_scope_boundaries() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let nested = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.set_focus_scope(nested, Some(FocusScope::default()));
    let from = child(&mut tree, root, 0.0);
    let fallback = child(&mut tree, root, 20.0);
    let inside = child(&mut tree, nested, 70.0);
    tree.node_mut(inside).unwrap().set_key("inside").unwrap();
    let action = ActionId(10);
    tree.set_click_action(inside, Some(action));

    for right in [
        NavTarget::Node(inside),
        NavTarget::Key("inside".into()),
        NavTarget::Action(action),
    ] {
        tree.set_nav_neighbors(
            from,
            Some(NavNeighbors {
                right,
                ..Default::default()
            }),
        );
        assert!(tree.set_focus_for_seat(root, P2, from));
        assert_eq!(
            tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default())
                .target,
            Some(fallback)
        );
    }
}

#[test]
fn explicit_links_follow_disabled_neighbors_and_cycles_fall_back_to_geometry() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let from = child(&mut tree, root, 0.0);
    let nearer = child(&mut tree, root, 20.0);
    let disabled = child(&mut tree, root, 40.0);
    let linked = child(&mut tree, root, 60.0);
    tree.set_click_action(disabled, Some(ActionId(6)));
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    tree.set_nav_neighbors(
        from,
        Some(NavNeighbors {
            right: NavTarget::Action(ActionId(6)),
            ..Default::default()
        }),
    );
    for (link, expected) in [(linked, linked), (from, nearer)] {
        tree.set_nav_neighbors(
            disabled,
            Some(NavNeighbors {
                right: NavTarget::Node(link),
                ..Default::default()
            }),
        );
        assert!(tree.set_focus_for_seat(root, P2, from));
        assert_eq!(
            tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default())
                .target,
            Some(expected)
        );
    }
}

#[test]
fn two_gamepads_navigate_and_activate_independent_traps_in_one_tree() {
    let mut tree = UiTree::new();
    tree.set_cue_capacity(128);
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let left = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let right = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for panel in [left, right] {
        tree.set_focus_scope(
            panel,
            Some(FocusScope {
                trap: true,
                ..Default::default()
            }),
        );
    }
    let a = child(&mut tree, left, 0.0);
    let _nearer = child(&mut tree, left, 15.0);
    let b = child(&mut tree, left, 40.0);
    let c = child(&mut tree, right, 20.0);
    let d = child(&mut tree, right, 70.0);
    assert!(tree.set_focus_for_seat(root, P1, a));
    assert!(tree.set_focus_for_seat(root, P2, c));
    for (target, action) in [(b, ActionId(10)), (d, ActionId(11))] {
        tree.set_click_action(target, Some(action));
        for trigger in [CueTrigger::Focus, CueTrigger::Click, CueTrigger::Boundary] {
            set_cue(&mut tree, target, trigger);
        }
    }
    tree.set_nav_neighbors(
        a,
        Some(NavNeighbors {
            right: NavTarget::Action(ActionId(10)),
            ..Default::default()
        }),
    );
    tree.set_nav_neighbors(
        c,
        Some(NavNeighbors {
            right: NavTarget::Block,
            down: NavTarget::Node(d),
            ..Default::default()
        }),
    );

    let blocked = tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default());
    assert!(blocked.consumed);
    assert_eq!(blocked.target, Some(c));
    assert_eq!(
        tree.dispatch(root, navigate(P2, NavDirection::Down), Default::default())
            .target,
        Some(d)
    );
    assert_eq!(tree.focused(), Some(a));
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Mouse);
    assert_eq!(
        tree.active_input_device_for_seat(P2),
        ActiveInputDevice::Gamepad
    );
    assert!(!tree.focus_visible());
    assert!(tree.focus_visible_for_seat(P2));
    assert_eq!(
        tree.dispatch(root, navigate(P1, NavDirection::Right), Default::default())
            .target,
        Some(b)
    );
    assert_eq!(tree.focused_seats().collect::<Vec<_>>(), [(P1, b), (P2, d)]);
    assert!(tree.pseudo_state(b).contains(PseudoState::FOCUS_VISIBLE));
    assert!(tree.pseudo_state(d).contains(PseudoState::FOCUS_VISIBLE));
    assert!(!tree.pseudo_state(c).contains(PseudoState::FOCUSED));
    assert_eq!(
        tree.dispatch(root, navigate(P1, NavDirection::Right), Default::default())
            .target,
        Some(b)
    );
    assert_eq!(
        tree.dispatch(root, confirm(P2), Default::default()).target,
        Some(d)
    );
    assert_eq!(
        tree.dispatch(root, confirm(P1), Default::default()).target,
        Some(b)
    );
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger {
            source: first, action: ActionId(11), seat: P2, surface: first_surface, tx: first_tx,
            source_kind: ChangeSource::Gamepad, payload: None, point: None, command_context: None,
        }, UiAction::Trigger {
            source: second, action: ActionId(10), seat: P1, surface: second_surface, tx: second_tx,
            source_kind: ChangeSource::Gamepad, payload: None, point: None, command_context: None,
        }] if *first == d && *second == b && *first_surface == tree.surface_origin(root) && first_surface == second_surface
            && first_tx != second_tx
    ));
    let cues = tree.drain_cues().collect::<Vec<_>>();
    assert_eq!(
        cues.iter()
            .map(|cue| (cue.seat, cue.source, cue.trigger, cue.source_kind))
            .collect::<Vec<_>>(),
        [
            (P2, d, CueTrigger::Focus, ChangeSource::Gamepad),
            (P1, b, CueTrigger::Focus, ChangeSource::Gamepad),
            (P1, b, CueTrigger::Boundary, ChangeSource::Gamepad),
            (P2, d, CueTrigger::Click, ChangeSource::Gamepad),
            (P1, b, CueTrigger::Click, ChangeSource::Gamepad),
        ]
    );
    assert!(cues.iter().all(|cue| cue.param == Some(0.75)));
}

#[test]
fn axis_trap_contains_fallback_and_forward_focus_uses_a_live_descendant() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let from = child(&mut tree, panel, 0.0);
    let wrapper = tree
        .spawn_child(panel, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let inside = child(&mut tree, wrapper, 35.0);
    let outside = child(&mut tree, root, 70.0);
    let below = child(&mut tree, root, 35.0);
    tree.node_mut(below)
        .unwrap()
        .set_bounds(Rect::new(35.0, 30.0, 10.0, 10.0))
        .unwrap();
    tree.set_click_action(inside, Some(ActionId(16)));
    tree.set_forward_focus(wrapper, Some(NavTarget::Action(ActionId(16))));
    tree.set_nav_neighbors(
        from,
        Some(NavNeighbors {
            right: NavTarget::Node(wrapper),
            ..Default::default()
        }),
    );
    tree.set_nav_trap(panel, NavTrap::HORIZONTAL);
    assert!(tree.set_focus_for_seat(root, P2, from));
    assert_eq!(
        tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default())
            .target,
        Some(inside)
    );
    let edge = tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default());
    assert!(edge.consumed);
    assert_eq!(edge.target, Some(inside));
    assert!(tree.pending_actions().is_empty());

    assert_eq!(
        tree.dispatch(root, navigate(P2, NavDirection::Down), Default::default())
            .target,
        Some(below)
    );
    assert!(tree.set_focus_for_seat(root, P2, wrapper));
    assert_eq!(tree.focused_for_seat(P2), Some(inside));
    tree.set_nav_trap(panel, NavTrap::empty());
    assert_eq!(
        tree.dispatch(root, navigate(P2, NavDirection::Right), Default::default())
            .target,
        Some(outside)
    );
    tree.set_pseudo_state(inside, PseudoState::DISABLED, true);
    assert!(!tree.set_focus_for_seat(root, P2, wrapper));
    assert_eq!(tree.focused_for_seat(P2), Some(outside));
}

#[test]
fn consecutive_directional_moves_keep_each_seats_band_when_the_origin_row_recycles() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = child(&mut tree, root, 0.0);
    let second = child(&mut tree, root, 80.0);
    let wide = child(&mut tree, root, 0.0);
    let left = child(&mut tree, root, 0.0);
    let right = child(&mut tree, root, 80.0);
    for (node, bounds) in [
        (wide, Rect::new(0.0, 20.0, 90.0, 10.0)),
        (left, Rect::new(0.0, 80.0, 10.0, 10.0)),
        (right, Rect::new(80.0, 80.0, 10.0, 10.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    }
    for (seat, from) in [(P1, first), (P2, second)] {
        assert!(tree.set_focus_for_seat(root, seat, from));
        assert_eq!(
            tree.dispatch(root, navigate(seat, NavDirection::Down), Default::default())
                .target,
            Some(wide)
        );
    }

    let old_identity = tree.semantics_id(first);
    tree.reset_interactive_subtrees([first]);
    tree.retire_occupant(first).unwrap();
    tree.node_mut(first)
        .unwrap()
        .set_bounds(Rect::new(80.0, 0.0, 10.0, 10.0))
        .unwrap();
    assert_ne!(tree.semantics_id(first), old_identity);

    for (seat, expected) in [(P1, left), (P2, right)] {
        assert_eq!(
            tree.dispatch(root, navigate(seat, NavDirection::Down), Default::default())
                .target,
            Some(expected)
        );
    }
}

#[test]
fn removal_skips_a_recovery_wrapper_that_would_forward_back_into_the_removed_subtree() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let wrapper = child(&mut tree, root, 0.0);
    let old = child(&mut tree, wrapper, 0.0);
    let fallback = child(&mut tree, root, 40.0);
    tree.set_focus_recovery(
        old,
        FocusRecovery {
            target: Some(wrapper),
        },
    );
    tree.set_forward_focus(wrapper, Some(NavTarget::Node(old)));
    assert!(tree.set_focus_for_seat(root, P2, old));

    assert!(tree.remove_subtree(old));

    assert_eq!(tree.focused_for_seat(P2), Some(fallback));
}

#[test]
fn recycle_recovery_rejects_forwarding_into_another_member_of_the_batch() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let old = child(&mut tree, root, 0.0);
    let wrapper = child(&mut tree, root, 10.0);
    let recycled = child(&mut tree, wrapper, 15.0);
    let fallback = child(&mut tree, root, 40.0);
    tree.set_forward_focus(wrapper, Some(NavTarget::Node(recycled)));
    assert!(tree.set_focus_for_seat(root, P2, old));

    tree.reset_interactive_subtrees([old, recycled]);

    assert_eq!(tree.focused_for_seat(P2), Some(fallback));
    assert!(!tree.pseudo_state(recycled).contains(PseudoState::FOCUSED));
}

#[test]
fn modal_return_focus_skips_a_forwarded_target_in_the_recycle_batch() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let wrapper = child(&mut tree, root, 0.0);
    let recycled = child(&mut tree, wrapper, 10.0);
    let fallback = child(&mut tree, root, 40.0);
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let inside = child(&mut tree, modal, 20.0);
    assert!(tree.set_focus_for_seat(root, P2, wrapper));
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused_for_seat(P2), Some(inside));
    tree.set_forward_focus(wrapper, Some(NavTarget::Node(recycled)));

    tree.reset_interactive_subtrees([modal, recycled]);

    assert_eq!(tree.focused_for_seat(P2), Some(fallback));
}

#[test]
fn a_forwarded_child_uses_its_wrappers_position_in_explicit_tab_order() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let before = child(&mut tree, root, 0.0);
    let wrapper = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let target = child(&mut tree, wrapper, 20.0);
    let after = child(&mut tree, root, 40.0);
    tree.set_forward_focus(wrapper, Some(NavTarget::Node(target)));
    tree.set_focus_scope(
        root,
        Some(FocusScope {
            tab_order: vec![before, wrapper, after],
            ..Default::default()
        }),
    );
    assert!(tree.set_focus_in(root, before));
    for (shift, expected) in [
        (false, target),
        (false, after),
        (true, target),
        (true, before),
    ] {
        let tab = InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                Modifiers {
                    shift,
                    ..Default::default()
                },
            ),
            repeat: false,
        };
        assert_eq!(
            tree.dispatch(root, tab, Default::default()).target,
            Some(expected)
        );
    }
}

#[test]
fn shared_engagement_and_controller_metadata_follow_their_seats() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let shared = child(&mut tree, root, 0.0);
    let other = child(&mut tree, root, 40.0);
    tree.set_click_action(shared, Some(ActionId(4)));
    for (seat, family) in [
        (P1, ControllerGlyphFamily::Xbox),
        (P2, ControllerGlyphFamily::PlayStation),
    ] {
        tree.set_controller_glyph_family_for_seat(seat, family);
        assert!(tree.set_focus_for_seat(root, seat, shared));
        assert_eq!(
            tree.controller_glyph_family_for_seat(seat),
            ControllerGlyphFamily::Kbm
        );
        assert!(
            tree.dispatch(root, confirm(seat), Default::default())
                .consumed
        );
        tree.set_gamepad_engaged_for_seat(seat, true);
        assert_eq!(tree.controller_glyph_family_for_seat(seat), family);
        assert!(tree.gamepad_engaged_for_seat(seat));
    }
    assert!(tree.pseudo_state(shared).contains(PseudoState::ENGAGED));
    tree.set_gamepad_engaged_for_seat(P2, false);
    assert!(!tree.gamepad_engaged_for_seat(P2));
    assert!(tree.gamepad_engaged_for_seat(P1));
    assert!(tree.pseudo_state(shared).contains(PseudoState::ENGAGED));
    assert_eq!(
        tree.dispatch(root, navigate(P1, NavDirection::Right), Default::default())
            .target,
        Some(other)
    );
    assert!(!tree.gamepad_engaged_for_seat(P1));
    assert!(!tree.pseudo_state(shared).contains(PseudoState::ENGAGED));

    tree.set_gamepad_engaged_for_seat(P2, true);
    assert!(tree.gamepad_engaged_for_seat(P2));
    tree.disconnect_gamepad_seat(P2);
    assert_eq!(tree.focused_for_seat(P2), None);
    assert_eq!(tree.focused(), Some(other));
    assert_eq!(
        tree.controller_glyph_family_for_seat(P2),
        ControllerGlyphFamily::Kbm
    );
    assert!(
        !tree
            .pseudo_state(shared)
            .intersects(PseudoState::FOCUSED | PseudoState::ENGAGED)
    );
    tree.set_gamepad_engaged_for_seat(P1, true);
    assert!(tree.gamepad_engaged_for_seat(P1));
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            seat: P1,
            device: ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    assert!(!tree.gamepad_engaged_for_seat(P1));
    assert_eq!(tree.focused(), Some(other));
    assert_eq!(
        tree.controller_glyph_family_for_seat(P1),
        ControllerGlyphFamily::Kbm
    );
}

#[test]
fn shared_focus_keeps_the_other_seats_visibility_and_primary_cursor() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, root, 0.0);
    tree.set_click_action(button, Some(ActionId(4)));
    let point = [5.0, 5.0];
    let _ = tree.dispatch(
        root,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    assert!(tree.set_focus_for_seat(root, P2, button));
    assert!(
        tree.dispatch(root, confirm(P2), Default::default())
            .consumed
    );
    let state = tree.pseudo_state(button);
    assert!(
        state.contains(PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE | PseudoState::HOVERED)
    );
    assert!(!tree.focus_visible());
    assert!(tree.focus_visible_for_seat(P2));
    tree.clear_focus_for_seat(P2);
    assert_eq!(tree.focused(), Some(button));
    let state = tree.pseudo_state(button);
    assert!(state.contains(PseudoState::FOCUSED | PseudoState::HOVERED));
    assert!(!state.contains(PseudoState::FOCUS_VISIBLE));
}

#[test]
fn cancel_routes_to_the_requesting_seat_without_cancelling_primary_ime_or_capture() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("input".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    let controller = child(&mut tree, root, 20.0);
    tree.set_event_actions(controller, &[(EventKind::Cancel, ActionId(9))]);
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.set_focus_for_seat(root, P2, controller));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "中文".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    let capture = PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: editor,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    let response = tree.dispatch(root, cancel(P2), Default::default());
    assert!(response.consumed);
    assert_eq!(response.target, Some(controller));
    assert!(tree.marked_range_utf16(editor).is_some());
    assert_eq!(tree.pointer_capture(PointerId::Mouse), Some(capture));
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger { source, action: ActionId(9), seat: P2, surface,
            source_kind: ChangeSource::Gamepad, .. }] if *source == controller && *surface == tree.surface_origin(root)
    ));
}

#[test]
fn modal_stack_restores_each_seat_and_removal_recovers_only_the_affected_focus() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let a = child(&mut tree, root, 0.0);
    let b = child(&mut tree, root, 40.0);
    let fallback = child(&mut tree, root, 80.0);
    tree.set_focus_recovery(
        b,
        FocusRecovery {
            target: Some(fallback),
        },
    );
    assert!(tree.set_focus_for_seat(root, P1, a));
    assert!(tree.set_focus_for_seat(root, P2, b));
    let lower = tree.spawn(NodeKind::Box, NodeStyle::default());
    let c = child(&mut tree, lower, 0.0);
    let d = child(&mut tree, lower, 20.0);
    tree.open_layer(root, Layer::new(lower, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(c));
    assert!(tree.set_focus_for_seat(root, P2, d));
    let upper = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, Layer::new(upper, LayerKind::Modal))
        .unwrap();
    assert_eq!(
        tree.focused_seats().collect::<Vec<_>>(),
        [(P1, upper), (P2, upper)]
    );
    assert!(tree.close_layer(upper));
    assert_eq!(tree.focused_seats().collect::<Vec<_>>(), [(P1, c), (P2, d)]);
    assert!(tree.close_layer(lower));
    assert_eq!(tree.focused_seats().collect::<Vec<_>>(), [(P1, a), (P2, b)]);
    assert!(tree.remove_subtree(b));
    assert_eq!(
        tree.focused_seats().collect::<Vec<_>>(),
        [(P1, a), (P2, fallback)]
    );
}

#[test]
fn dispatch_from_the_outer_surface_expands_focus_recovery_to_its_siblings() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let panel = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let item = child(&mut tree, panel, 0.0);
    let other = child(&mut tree, root, 40.0);
    assert!(tree.set_focus_for_seat(panel, P2, item));
    assert_eq!(
        tree.dispatch(root, confirm(P2), Default::default()).target,
        Some(item)
    );
    assert!(tree.remove_subtree(panel));
    assert_eq!(tree.focused_for_seat(P2), Some(other));
}

#[test]
fn opening_an_outer_modal_moves_focus_from_a_subsurface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let sub = child(&mut tree, root, 0.0);
    let item = child(&mut tree, sub, 0.0);
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let inside = child(&mut tree, modal, 40.0);
    assert!(tree.set_focus_for_seat(sub, P2, item));
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused_for_seat(P2), Some(inside));
    assert_eq!(
        tree.dispatch(root, confirm(P2), Default::default()).target,
        Some(inside)
    );
    assert!(tree.close_layer(modal));
    assert_eq!(tree.focused_for_seat(P2), Some(item));
}

#[test]
fn focus_scope_branch_admits_pointer_and_focus_then_retires_with_its_opening() {
    use fret_core::behaviors::{DismissReason, Interaction, OutsidePressPolicy};

    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    for (node, bounds) in [
        (surface, Rect::new(0.0, 0.0, 250.0, 100.0)),
        (modal, Rect::new(10.0, 0.0, 80.0, 50.0)),
        (branch, Rect::new(120.0, 0.0, 80.0, 50.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    }
    let modal_item = child(&mut tree, modal, 10.0);
    let portal_item = child(&mut tree, branch, 120.0);
    for item in [modal_item, portal_item] {
        tree.set_control_activation(item, true);
    }
    tree.open_layer(
        surface,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(modal_item);
            layer.dismiss_on_backdrop = true;
            layer.dismiss_on_focus_outside = true;
            layer.managed_dismissal = true;
            layer.outside_press = OutsidePressPolicy::Sloppy;
        }),
    )
    .unwrap();
    let overlay = Layer::new(branch, LayerKind::HoverCard).with(|layer| {
        layer.dismiss_on_backdrop = true;
        layer.dismiss_on_focus_outside = true;
        layer.managed_dismissal = true;
        layer.outside_press = OutsidePressPolicy::Sloppy;
    });
    tree.open_layer(surface, overlay).unwrap();
    assert!(!tree.can_interact_in(surface, portal_item, Interaction::Focus));
    assert!(tree.set_focus_scope_branch(modal, branch, true));
    let record = tree.scope_tree().presentation_scope(modal).unwrap();
    let branches = tree.scope_tree().focus_scope_branches(record.id);
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].branch, tree.occupant_id(branch).unwrap());
    assert_eq!(tree.hit_test(surface, [125.0, 5.0]), Some(portal_item));
    assert!(tree.set_focus_in(surface, portal_item));
    assert!(tree.drain_dismiss_attempts().next().is_none());
    assert!(tree.set_focus_in(surface, modal_item));
    let focus_outside = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(
        (focus_outside.root, focus_outside.reason),
        (branch, DismissReason::FocusOutside)
    );
    assert!(tree.resolve_dismiss_attempt(focus_outside, false));
    let _ = tree.dispatch(
        surface,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [15.0, 5.0]),
        Default::default(),
    );
    let pointer_outside = tree.drain_dismiss_attempts().next().unwrap();
    assert_eq!(
        (pointer_outside.root, pointer_outside.reason),
        (branch, DismissReason::PointerDownOutside)
    );
    assert!(tree.resolve_dismiss_attempt(pointer_outside, true));
    tree.open_layer(surface, overlay).unwrap();
    assert!(!tree.can_interact_in(surface, portal_item, Interaction::Focus));
    assert!(tree.layers().contains(modal));
}

#[test]
fn physical_hover_cue_uses_the_triggering_seat() {
    use fret_core::{InputDeviceId, PointerDispatchOptions};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0))
        .unwrap();
    let target = child(&mut tree, root, 10.0);
    tree.set_control_activation(target, true);
    tree.set_cue_capacity(4);
    set_cue(&mut tree, target, CueTrigger::Hover);
    let device = InputDeviceId(16);
    tree.set_pointer_device_seat(device, P2);
    let primary_device = tree.active_input_device_for_seat(P1);
    let response = tree.dispatch_with_pointer_options(
        root,
        PointerPhase::Move([20.0, 0.0]).at(PointerId::Mouse, [15.0, 5.0]),
        Default::default(),
        PointerDispatchOptions {
            device: Some(device),
            ..Default::default()
        },
    );
    assert_eq!(response.target, Some(target));
    let cues: Vec<_> = tree.drain_cues().collect();
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].seat, cues[0].trigger), (P2, CueTrigger::Hover));
    assert_eq!(
        tree.active_input_device_for_seat(P2),
        ActiveInputDevice::Mouse
    );
    assert_eq!(tree.active_input_device_for_seat(P1), primary_device);
}

#[test]
fn cancel_and_escape_only_release_pointer_captures_for_their_own_seat() {
    use fret_core::PointerDispatchOptions;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 120.0, 40.0))
        .unwrap();
    let first = child(&mut tree, root, 0.0);
    let second = child(&mut tree, root, 20.0);
    let p1_device = InputDeviceId(21);
    let p2_device = InputDeviceId(22);
    tree.set_pointer_device_seat(p1_device, P1);
    tree.set_pointer_device_seat(p2_device, P2);

    let p1_capture = PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: first,
        pointer_lock: false,
        cancel_on_escape: true,
    };
    let p2_capture = PointerCapture {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        target: second,
        pointer_lock: false,
        cancel_on_escape: true,
    };

    assert!(tree.capture_pointer_for_device(p1_device, p1_capture));
    assert!(tree.capture_pointer_for_device(p2_device, p2_capture));

    // P1's Escape releases only P1's capture; P2's capture survives intact.
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert!(
        tree.pointer_capture_for_device(p1_device, PointerId::Mouse)
            .is_none()
    );
    assert_eq!(
        tree.pointer_capture_for_device(p2_device, PointerId::Mouse)
            .map(|c| c.target),
        Some(second)
    );

    // Re-capture for P1; P2's Cancel releases only P2's capture.
    assert!(tree.capture_pointer_for_device(p1_device, p1_capture));
    let _ = tree.dispatch(
        root,
        InputEvent::Cancel {
            seat: P2,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert!(
        tree.pointer_capture_for_device(p2_device, PointerId::Mouse)
            .is_none()
    );
    assert_eq!(
        tree.pointer_capture_for_device(p1_device, PointerId::Mouse)
            .map(|c| c.target),
        Some(first)
    );

    // Sanity check: P1 can still route pointer events to its surviving capture.
    let response = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [5.0, 5.0],
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(p1_device),
            ..Default::default()
        },
    );
    assert_eq!(response.target, Some(first));
}

#[test]
fn secondary_mouse_uses_its_own_seat_active_stack_policy_independently_of_primary() {
    use fret_core::input::PointerDispatchOptions;
    use fret_core::{InputRoutePolicy, InputRoutingVerdict};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0))
        .unwrap();
    let btn = child(&mut tree, root, 0.0);
    tree.set_event_actions(btn, &[(EventKind::Click, ActionId(701))]);
    tree.set_active_stack_scope(root, Some(InputRoutePolicy::UiThenEngine));
    let p1_mouse = InputDeviceId(71);
    let p2_mouse = InputDeviceId(72);
    tree.set_pointer_device_seat(p1_mouse, P1);
    tree.set_pointer_device_seat(p2_mouse, P2);

    // P1 = EngineOnly, P2 = UiOnly: P2 click must hit UI and fire action on P2, while P1 passes to engine.
    assert!(tree.set_active_stack_policy_for_seat(root, P1, Some(InputRoutePolicy::EngineOnly)));
    assert!(tree.set_active_stack_policy_for_seat(root, P2, Some(InputRoutePolicy::UiOnly)));

    let p1_down = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(p1_mouse),
            ..Default::default()
        },
    );
    assert_eq!(p1_down.verdict, InputRoutingVerdict::PassToEngine);

    for ev in [
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
    ] {
        let resp = tree.dispatch_with_pointer_options(
            root,
            ev,
            Default::default(),
            PointerDispatchOptions {
                device: Some(p2_mouse),
                ..Default::default()
            },
        );
        assert_ne!(resp.verdict, InputRoutingVerdict::PassToEngine);
    }
    let actions: Vec<_> = tree.drain_actions().collect();
    assert!(actions.iter().any(|a| matches!(
        a,
        fret_core::UiAction::Trigger {
            action: ActionId(701),
            seat,
            ..
        } if *seat == P2
    )));

    // Reverse: P1 = UiOnly, P2 = EngineOnly; switching P1 must NOT cancel an active P2 hold when P2 is UiOnly.
    assert!(tree.set_active_stack_policy_for_seat(root, P1, Some(InputRoutePolicy::UiOnly)));
    assert!(tree.set_active_stack_policy_for_seat(root, P2, Some(InputRoutePolicy::EngineOnly)));
    let p2_down = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(p2_mouse),
            ..Default::default()
        },
    );
    assert_eq!(p2_down.verdict, InputRoutingVerdict::PassToEngine);
}

#[test]
fn retiring_seat_cancels_held_pointer_press_without_falling_back_to_primary() {
    use fret_core::input::PointerDispatchOptions;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0))
        .unwrap();
    let btn = child(&mut tree, root, 0.0);
    tree.set_event_actions(btn, &[(EventKind::Click, ActionId(702))]);
    let p2_mouse = InputDeviceId(88);
    tree.set_pointer_device_seat(p2_mouse, P2);

    let _ = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(p2_mouse),
            ..Default::default()
        },
    );
    tree.retire_input_seat(P2);

    // Stale trailing PointerUp from disconnected P2 mouse must NOT activate btn as P1!
    let _ = tree.dispatch_with_pointer_options(
        root,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        },
        Default::default(),
        PointerDispatchOptions {
            device: Some(p2_mouse),
            ..Default::default()
        },
    );
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn clearing_seat_default_scope_preserves_independent_active_stack_policy() {
    use fret_core::InputRoutePolicy;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let pane = child(&mut tree, root, 0.0);
    tree.set_active_stack_scope(root, Some(InputRoutePolicy::UiThenEngine));
    assert!(tree.set_seat_default_scope(P2, Some(pane)));
    assert!(tree.set_active_stack_policy_for_seat(root, P2, Some(InputRoutePolicy::EngineOnly)));
    assert_eq!(
        tree.input_route_policy_for_seat(root, P2, pane),
        InputRoutePolicy::EngineOnly
    );

    // Clearing P2's default scope must NOT wipe P2's independent ActiveStack policy!
    assert!(tree.set_seat_default_scope(P2, None));
    assert_eq!(
        tree.input_route_policy_for_seat(root, P2, pane),
        InputRoutePolicy::EngineOnly
    );
}

#[test]
fn nested_popover_pending_outside_press_shields_ancestor_layer_from_blur_dismiss() {
    use fret_core::behaviors::OutsidePressPolicy;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0))
        .unwrap();
    let dialog_btn = child(&mut tree, root, 260.0);
    let parent_pop = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(parent_pop)
        .unwrap()
        .set_bounds(Rect::new(10.0, 10.0, 200.0, 160.0))
        .unwrap();
    let child_trigger = child(&mut tree, parent_pop, 20.0);
    let child_pop = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(child_pop)
        .unwrap()
        .set_bounds(Rect::new(40.0, 40.0, 120.0, 80.0))
        .unwrap();
    let child_btn = child(&mut tree, child_pop, 50.0);

    tree.open_layer(
        root,
        Layer::new(parent_pop, LayerKind::Popover).with(|l| {
            l.dismiss_on_backdrop = true;
            l.managed_dismissal = true;
            l.outside_press = OutsidePressPolicy::Intentional;
        }),
    )
    .unwrap();
    tree.open_layer(
        root,
        Layer::new(child_pop, LayerKind::Popover).with(|l| {
            l.anchor = Some(child_trigger);
            l.parent_layer = Some(parent_pop);
            l.dismiss_on_backdrop = true;
            l.managed_dismissal = true;
            l.outside_press = OutsidePressPolicy::Intentional;
        }),
    )
    .unwrap();
    assert!(tree.set_focus_in(root, child_btn));

    // Press down on dialog_btn outside both popovers (holding before releasing inside child_pop).
    let _ = tree.dispatch(
        root,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [265.0, 5.0],
        },
        Default::default(),
    );
    assert!(tree.has_pending_outside_press(child_pop));
    assert!(
        tree.has_pending_outside_press(parent_pop),
        "ancestor popover must see the nested child's pending outside press"
    );
    let _ = dialog_btn;
}
