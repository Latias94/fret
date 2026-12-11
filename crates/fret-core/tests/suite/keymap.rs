use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use fret_core::behaviors::{Layer, LayerKind};
use fret_core::{
    ActionId, CommandAvailability, CommandDescriptor, ContextTag, EventKind, InputEvent,
    InputResponse, KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind,
    NodeStyle, SeatId, ShortcutPlatform, ShortcutStroke, UiAction, UiTree,
};

#[test]
fn another_seats_capture_or_transfer_preserves_live_chords_and_their_timeout() {
    use fret_core::input::{DragKindId, DragPayload, PointerCapture};
    use fret_core::{
        InputDeviceId, PhysicalSequenceId, PointerButton, PointerId, PointerSequenceKey,
    };

    let second = SeatId(1);
    let device = InputDeviceId(2);
    for transfer in [false, true] {
        let (mut tree, surface, primary_target) = setup();
        assert!(!tree.advance_keymap_clock(std::time::Duration::ZERO));
        let drag_target = focusable(&mut tree, surface);
        assert!(tree.set_focus_for_seat(surface, second, drag_target));
        tree.set_pointer_device_seat(device, second);
        let [fallback, complete, other] = [ActionId(1), ActionId(2), ActionId(3)];
        commands(&mut tree, &[fallback, complete, other]);
        assert!(tree.install_keymap(
            surface,
            vec![
                KeyBinding::new(shortcut(&[KeyCode::Function(2)]), fallback),
                KeyBinding::new(
                    shortcut(&[KeyCode::Function(2), KeyCode::Function(3)]),
                    complete
                ),
                KeyBinding::new(shortcut(&[KeyCode::GamepadL1, KeyCode::GamepadR1]), other),
            ],
        ));
        let gamepad = |tree: &mut UiTree, button| {
            tree.dispatch(
                surface,
                InputEvent::GamepadButton {
                    seat: second,
                    button,
                    pressed: true,
                    repeat: false,
                },
                Default::default(),
            )
        };
        assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
        assert!(gamepad(&mut tree, KeyCode::GamepadL1).consumed);
        assert_eq!(tree.pending_key_chords().count(), 2);

        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        if transfer {
            tree.set_drag_source(drag_target, Some(DragPayload::new(DragKindId(7), 42)));
            let key = PointerSequenceKey {
                device,
                pointer,
                button,
                sequence: PhysicalSequenceId(1),
            };
            let gesture = tree
                .begin_pointer_sequence(surface, second, key, [0.0; 2], 1)
                .unwrap();
            tree.register_transfer_drag_candidate(gesture, drag_target, 1, 6.0, false)
                .unwrap();
            assert!(tree.seal_pointer_sequence(gesture).is_empty());
            let _ = tree.advance_pointer_sequence(key, [20.0, 0.0], 2);
            assert!(tree.transfer_drag(key).is_some());
        } else {
            assert!(tree.capture_pointer_for_device(
                device,
                PointerCapture {
                    id: pointer,
                    target: drag_target,
                    button,
                    pointer_lock: false,
                    cancel_on_escape: false
                },
            ));
            assert!(tree.transfer_pointer_capture_for_device(device, pointer, primary_target));
        }

        assert_eq!(
            tree.pending_key_chords()
                .map(|chord| chord.seat)
                .collect::<Vec<_>>(),
            [SeatId::PRIMARY],
        );
        let _ = gamepad(&mut tree, KeyCode::GamepadR1);
        assert!(tree.pending_actions().is_empty());
        assert!(key(&mut tree, surface, KeyCode::Function(3)).consumed);
        assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
        assert!(tree.advance_keymap_clock(std::time::Duration::from_secs(1)));
        assert_eq!(action_ids(&mut tree), [complete, fallback]);
    }
}

fn character(name: &str) -> KeyCode {
    KeyCode::Character(name.into())
}

fn shortcut(keys: &[KeyCode]) -> KeyChord {
    KeyChord::new(
        keys.iter()
            .cloned()
            .map(|key| KeyStroke::logical(key, Modifiers::default()).into()),
    )
    .unwrap()
}

fn key(tree: &mut UiTree, surface: NodeId, code: KeyCode) -> InputResponse {
    tree.dispatch(
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(code, Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    )
}

fn setup() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let node = focusable(&mut tree, surface);
    tree.set_focus(Some(node));
    (tree, surface, node)
}

fn focusable(tree: &mut UiTree, parent: NodeId) -> NodeId {
    tree.spawn_child(
        parent,
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    )
    .unwrap()
}

fn commands(tree: &mut UiTree, ids: &[ActionId]) {
    let registry = tree.commands_mut();
    for &id in ids {
        registry.register(CommandDescriptor::new(id, "Test command"));
    }
}

fn action_ids(tree: &mut UiTree) -> Vec<ActionId> {
    tree.drain_actions()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => action,
            unexpected => panic!("unexpected action {unexpected:?}"),
        })
        .collect()
}

#[test]
fn longer_chords_win_and_timeout_uses_the_last_complete_prefix() {
    let (mut tree, surface, _) = setup();
    let [a, ab, abcd] = [ActionId(1), ActionId(2), ActionId(3)];
    commands(&mut tree, &[a, ab, abcd]);
    let bindings = [
        (&["a"][..], a),
        (&["a", "b"], ab),
        (&["a", "b", "c", "d"], abcd),
    ]
    .into_iter()
    .map(|(keys, action)| {
        let keys = keys.iter().map(|&key| character(key)).collect::<Vec<_>>();
        KeyBinding::new(shortcut(&keys), action)
    })
    .collect();
    assert!(tree.install_keymap(surface, bindings));

    assert!(key(&mut tree, surface, character("a")).consumed);
    assert!(tree.has_active_animations());
    let pending = tree.pending_key_chord().unwrap();
    assert_eq!(pending.surface, surface);
    assert_eq!(pending.seat, SeatId::PRIMARY);
    assert_eq!(pending.fallback_action, Some(a));
    assert_eq!(pending.label(ShortcutPlatform::Control), "A");
    assert!(tree.wants_keyboard(surface));
    assert!(tree.tick_animations(0.75));
    let repeat = tree.dispatch(
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(character("a"), Modifiers::default()),
            repeat: true,
        },
        Default::default(),
    );
    assert!(repeat.consumed);
    assert_eq!(tree.pending_key_chord().unwrap().remaining_seconds, 0.25);
    for stroke in ["b", "c", "d"] {
        assert!(key(&mut tree, surface, character(stroke)).consumed);
    }
    assert!(tree.pending_key_chord().is_none());
    assert_eq!(action_ids(&mut tree), [abcd]);

    for stroke in ["a", "b", "c"] {
        assert!(key(&mut tree, surface, character(stroke)).consumed);
    }
    assert_eq!(tree.pending_key_chord().unwrap().fallback_action, Some(ab));
    assert!(tree.pending_actions().is_empty());
    assert!(tree.tick_animations(1.0));
    assert!(tree.pending_key_chord().is_none());
    assert_eq!(action_ids(&mut tree), [ab]);

    assert!(key(&mut tree, surface, character("a")).consumed);
    assert!(tree.tick_animations(1.0));
    assert_eq!(action_ids(&mut tree), [a]);
}

#[test]
fn mismatched_stroke_runs_the_normal_key_route_once() {
    let (mut tree, surface, node) = setup();
    let [short, long, standalone, ordinary] = [ActionId(1), ActionId(2), ActionId(3), ActionId(4)];
    commands(&mut tree, &[short, long, standalone]);
    tree.set_event_actions(node, &[(EventKind::KeyDown, ordinary)]);
    assert!(tree.install_keymap(
        surface,
        vec![
            KeyBinding::new(shortcut(&[character("a")]), short),
            KeyBinding::new(
                shortcut(&[character("a"), character("b"), character("c")]),
                long
            ),
            KeyBinding::new(shortcut(&[character("s")]), standalone),
        ]
    ));

    assert!(key(&mut tree, surface, character("a")).consumed);
    assert!(key(&mut tree, surface, character("x")).consumed);
    assert_eq!(action_ids(&mut tree), [ordinary]);
    assert!(tree.pending_key_chord().is_none());
    assert!(!tree.tick_animations(1.0));

    assert!(key(&mut tree, surface, character("a")).consumed);
    assert!(key(&mut tree, surface, character("s")).consumed);
    assert_eq!(action_ids(&mut tree), [standalone]);
}

#[test]
fn timeout_rechecks_enablement_and_invalidates_the_pending_status() {
    let (mut tree, surface, _) = setup();
    let [short, long] = [ActionId(1), ActionId(2)];
    let enabled = Arc::new(AtomicBool::new(true));
    let host_state = Arc::clone(&enabled);
    tree.commands_mut().register(
        CommandDescriptor::new(short, "Short")
            .with_enablement(move |_, _, _| host_state.load(Ordering::Relaxed)),
    );
    commands(&mut tree, &[long]);
    assert!(tree.install_keymap(
        surface,
        vec![
            KeyBinding::new(shortcut(&[character("a")]), short),
            KeyBinding::new(
                shortcut(&[character("a"), character("b"), character("c")]),
                long
            ),
        ]
    ));
    assert!(key(&mut tree, surface, character("a")).consumed);
    assert_eq!(
        tree.pending_key_chord().unwrap().fallback_action,
        Some(short)
    );
    enabled.store(false, Ordering::Relaxed);
    assert!(tree.tick_animations(1.0));
    assert!(tree.pending_key_chord().is_none());
    assert!(tree.pending_actions().is_empty());
    assert!(tree.take_anim_frame_request());
    assert!(key(&mut tree, surface, character("a")).consumed);
    assert_eq!(
        tree.pending_key_chord().unwrap().fallback_action,
        Some(short)
    );
    assert!(tree.tick_animations(1.0));
    assert!(tree.pending_key_chord().is_none());
    assert_eq!(
        tree.last_shortcut_availability(),
        Some(&CommandAvailability::Disabled { reason: None })
    );
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn replacing_and_uninstalling_keymaps_are_local_to_the_mount() {
    let (mut tree, surface, first) = setup();
    let second = focusable(&mut tree, surface);
    for node in [first, second] {
        tree.set_key_context(node, Some(ContextTag("editor".into())));
    }
    let [a, b, c] = [ActionId(1), ActionId(2), ActionId(3)];
    commands(&mut tree, &[a, b, c]);
    let binding = |action, keys: &[u8]| {
        let keys = keys
            .iter()
            .copied()
            .map(KeyCode::Function)
            .collect::<Vec<_>>();
        let mut binding = KeyBinding::new(shortcut(&keys), action);
        binding.context = Some(ContextTag("editor".into()));
        binding
    };
    assert!(tree.install_keymap(first, vec![binding(a, &[2]), binding(c, &[2, 3, 5])]));
    assert!(tree.install_keymap(second, vec![binding(b, &[2])]));
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(tree.pending_key_chord().is_some());
    assert!(tree.install_keymap(second, vec![binding(b, &[2])]));
    assert!(tree.pending_key_chord().is_some());
    assert!(tree.install_keymap(first, vec![binding(a, &[4])]));
    assert!(tree.pending_key_chord().is_none());
    assert!(!tree.tick_animations(1.0));
    assert!(!key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(key(&mut tree, surface, KeyCode::Function(4)).consumed);
    assert_eq!(action_ids(&mut tree), [a]);

    tree.set_focus(Some(second));
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(!key(&mut tree, surface, KeyCode::Function(4)).consumed);
    assert_eq!(action_ids(&mut tree), [b]);
    assert!(tree.uninstall_keymap(first));
    tree.set_focus(Some(first));
    assert!(!key(&mut tree, surface, KeyCode::Function(4)).consumed);
    assert!(tree.remove_subtree(second));
    assert!(!tree.uninstall_keymap(second));
    assert!(!tree.install_keymap(second, vec![binding(b, &[2])]));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn dropping_a_mount_owner_retires_its_chord_with_the_root_still_live() {
    let (mut tree, surface, mount) = setup();
    let [short, long] = [ActionId(1), ActionId(2)];
    commands(&mut tree, &[short, long]);
    let bindings = vec![
        KeyBinding::new(shortcut(&[KeyCode::Function(2)]), short),
        KeyBinding::new(
            shortcut(&[
                KeyCode::Function(2),
                KeyCode::Function(3),
                KeyCode::Function(4),
            ]),
            long,
        ),
    ];
    let lease = Arc::new(());
    let owner = Arc::downgrade(&lease);
    assert!(tree.install_owned_keymap(mount, bindings, owner.clone()));
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(tree.pending_key_chord().is_some());
    drop(lease);
    assert!(tree.kind(mount).is_some());
    assert_eq!(tree.focused(), Some(mount));
    assert!(tree.pending_key_chord().is_none());
    assert!(!tree.tick_animations(1.0));
    assert!(!key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(tree.pending_actions().is_empty());

    let direct = KeyBinding::new(shortcut(&[KeyCode::Function(2)]), short);
    assert!(tree.install_keymap(mount, vec![direct]));
    assert!(!tree.install_owned_keymap(mount, Vec::new(), owner));
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert_eq!(action_ids(&mut tree), [short]);
}

#[test]
fn dropping_an_inner_owner_preserves_a_matching_outer_chord() {
    let (mut tree, surface, inner) = setup();
    let [outer, nested] = [ActionId(1), ActionId(2)];
    commands(&mut tree, &[outer, nested]);
    let binding = |first, second, action| {
        KeyBinding::new(
            shortcut(&[KeyCode::Function(first), KeyCode::Function(second)]),
            action,
        )
    };
    assert!(tree.install_keymap(surface, vec![binding(2, 3, outer)]));
    for first in [4, 2] {
        let lease = Arc::new(());
        assert!(tree.install_owned_keymap(
            inner,
            vec![binding(first, 5, nested)],
            Arc::downgrade(&lease)
        ));
        assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
        drop(lease);
        assert!(tree.pending_key_chord().is_some());
        assert!(key(&mut tree, surface, KeyCode::Function(3)).consumed);
        assert_eq!(action_ids(&mut tree), [outer]);
    }
}

#[test]
fn a_live_outer_fallback_times_out_after_the_inner_continuation_is_revoked() {
    let (mut tree, surface, inner) = setup();
    let [outer, nested] = [ActionId(1), ActionId(2)];
    commands(&mut tree, &[outer, nested]);
    assert!(tree.install_keymap(
        surface,
        vec![KeyBinding::new(shortcut(&[KeyCode::Function(2)]), outer)]
    ));
    let lease = Arc::new(());
    assert!(tree.install_owned_keymap(
        inner,
        vec![KeyBinding::new(
            shortcut(&[KeyCode::Function(2), KeyCode::Function(5),]),
            nested
        )],
        Arc::downgrade(&lease)
    ));
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    drop(lease);
    assert_eq!(
        tree.pending_key_chord().unwrap().fallback_action,
        Some(outer)
    );
    assert!(tree.tick_animations(1.0));
    assert_eq!(action_ids(&mut tree), [outer]);
}

#[test]
fn a_modal_or_active_ime_cancels_the_waiting_shortcut_without_firing_it() {
    let (mut tree, surface, focused) = setup();
    let [short, long] = [ActionId(1), ActionId(2)];
    commands(&mut tree, &[short, long]);
    tree.set_shortcut_platform(ShortcutPlatform::Control);
    let primary = ShortcutStroke {
        stroke: KeyStroke::logical(character("k"), Modifiers::default()),
        primary: true,
    };
    let long_chord = KeyChord::new([
        primary.clone(),
        KeyStroke::logical(character("x"), Modifiers::default()).into(),
        KeyStroke::logical(character("y"), Modifiers::default()).into(),
    ])
    .unwrap();
    assert!(tree.install_keymap(
        surface,
        vec![
            KeyBinding {
                allow_in_text_input: true,
                ..KeyBinding::new(KeyChord::single(primary), short)
            },
            KeyBinding {
                allow_in_text_input: true,
                ..KeyBinding::new(long_chord, long)
            },
        ]
    ));
    let prefix = |tree: &mut UiTree| {
        tree.dispatch(
            surface,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(
                    character("k"),
                    ShortcutPlatform::Control.primary_modifiers(),
                ),
                repeat: false,
            },
            Default::default(),
        )
    };
    assert!(prefix(&mut tree).consumed);
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(tree.pending_key_chord().is_none());
    let _ = prefix(&mut tree);
    assert!(tree.pending_key_chord().is_none());
    assert!(!tree.tick_animations(1.0));
    assert!(tree.close_layer(modal));

    let editor = tree
        .spawn_child(
            surface,
            NodeKind::Text("text".into()),
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_focus(Some(editor));
    tree.set_text_editing(editor, true);
    assert!(prefix(&mut tree).consumed);
    assert!(tree.pending_key_chord().is_some());
    assert!(
        tree.dispatch(
            surface,
            InputEvent::TextCommit("あ".into()),
            Default::default()
        )
        .consumed
    );
    assert!(tree.pending_key_chord().is_none());
    let _ = tree.tick_animations(1.0);
    assert!(tree.pending_actions().is_empty());

    assert!(prefix(&mut tree).consumed);
    assert!(tree.pending_key_chord().is_some());
    assert!(
        tree.dispatch(
            surface,
            InputEvent::ImePreedit {
                text: "你".into(),
                selection_utf16: None,
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.pending_key_chord().is_none());
    let _ = prefix(&mut tree);
    assert!(tree.pending_key_chord().is_none());
    assert!(
        tree.dispatch(
            surface,
            InputEvent::TextCommit("你".into()),
            Default::default()
        )
        .consumed
    );
    let _ = tree.tick_animations(1.0);
    assert!(tree.pending_actions().is_empty());
    tree.set_focus(Some(focused));
    assert!(prefix(&mut tree).consumed);
    assert!(tree.tick_animations(1.0));
    assert_eq!(action_ids(&mut tree), [short]);
}

#[test]
fn unrelated_overlays_leave_the_prefix_in_its_own_surface() {
    let (mut tree, surface, _) = setup();
    let action = ActionId(1);
    commands(&mut tree, &[action]);
    assert!(tree.install_keymap(
        surface,
        vec![KeyBinding::new(
            shortcut(&[KeyCode::Function(2), KeyCode::Function(3)]),
            action,
        )]
    ));
    let tooltip = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(surface, Layer::new(tooltip, LayerKind::Tooltip))
        .unwrap();
    assert!(key(&mut tree, surface, KeyCode::Function(2)).consumed);
    assert!(tree.close_layer(tooltip));
    let other_surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(other_surface, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.pending_key_chord().unwrap().surface, surface);
    assert!(key(&mut tree, surface, KeyCode::Function(3)).consumed);
    assert_eq!(action_ids(&mut tree), [action]);
}
