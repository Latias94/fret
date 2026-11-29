use fret_core::behaviors::{Layer, LayerKind};
use fret_core::input::{
    ContextTag, CueId, CueSpec, CueTrigger, CursorIcon, HapticKind, KeyBinding, KeyCode, KeyStroke,
    Modifiers, PointerCapture,
};
use fret_core::{
    ActionId, ActionInterner, ActiveInputDevice, ChangeSource, CommitPolicy, EditPhase, InputEvent,
    NavDirection, NodeId, NodeKind, NodeStyle, PathId, PointerButton, PointerEvents, PointerId,
    PseudoState, Ray3, Transform2d, UiAction, UiTree, WorldUiHit, WorldUiQuad, WriteBinding,
    ray_plane_to_ui_point,
};
use fret_render::{Rect, TextureId};

#[test]
fn ray_plane_projects_3d_ray_into_ui_pixels() {
    let quad = WorldUiQuad {
        origin: [0.0, 0.0, -2.0],
        right: [1.0, 0.0, 0.0],
        down: [0.0, -1.0, 0.0],
        width_px: 400.0,
        height_px: 200.0,
        pixels_per_unit: 100.0,
    };
    let hit = ray_plane_to_ui_point(
        Ray3 {
            origin: [0.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        quad,
    );
    assert_eq!(
        hit,
        Some(WorldUiHit {
            x: 200.0,
            y: 100.0,
            distance: 2.0,
            front_facing: true
        })
    );
    let back = ray_plane_to_ui_point(
        Ray3 {
            origin: [0.0, 0.0, -4.0],
            dir: [0.0, 0.0, 2.0],
        },
        quad,
    )
    .unwrap();
    assert_eq!((back.distance, back.front_facing), (1.0, false));

    let miss = ray_plane_to_ui_point(
        Ray3 {
            origin: [5.0, 0.0, 0.0],
            dir: [0.0, 0.0, -1.0],
        },
        quad,
    );
    assert_eq!(miss, None);
}

#[test]
fn action_names_have_stable_identifiers() {
    let mut actions = ActionInterner::default();
    let open = actions.intern("menu.open");
    assert_ne!(open, actions.intern("menu.close"));
    assert_eq!(actions.intern("menu.open"), open);
    assert_eq!(actions.resolve(open), Some("menu.open"));
    assert_eq!(actions.resolve(ActionId(u32::MAX)), None);
}

#[test]
fn removing_the_last_dispatched_root_leaves_new_editors_interactive() {
    let mut tree = UiTree::new();
    let old = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.dispatch_input(
        old,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
    assert!(tree.remove_subtree(old));

    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, true);
    tree.set_focus(Some(editor));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.is_text_editing(editor));
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    assert!(tree.paste_text(root, " recovered", ChangeSource::Keyboard));
    assert_eq!(
        tree.kind(editor),
        Some(&NodeKind::Text("draft recovered".into()))
    );
}

#[test]
fn a_modal_with_a_nested_focus_trap_owns_the_keyboard_and_restores_focus() {
    use fret_core::behaviors::FocusScope;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let before = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trap = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(modal, trap).unwrap();
    let button = child(&mut tree, trap, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_focus_scope(
        trap,
        FocusScope {
            trap: true,
            ..Default::default()
        },
    );
    tree.set_focus(Some(before));
    for kind in [LayerKind::Modal, LayerKind::Menu] {
        tree.open_layer(
            root,
            Layer {
                root: modal,
                kind,
                anchor: Some(before),
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts: true,
                hide_on_close: false,
            },
        )
        .unwrap();
        assert_eq!(tree.focused(), Some(button));
        assert!(tree.wants_keyboard(root));
        assert!(tree.close_layer(modal));
        assert_eq!(tree.focused(), Some(before));
        assert!(!tree.wants_keyboard(root));
    }
}

#[test]
fn detaching_a_branch_closes_layers_inside_it_and_layers_anchored_to_it() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let attached = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchored = tree.spawn(NodeKind::Box, NodeStyle::default());
    let anchor = child(&mut tree, branch, Rect::new(0.0, 0.0, 10.0, 10.0));
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, attached).unwrap();
    for (layer, anchor) in [(attached, None), (anchored, Some(anchor))] {
        tree.open_layer(
            root,
            Layer {
                root: layer,
                anchor,
                kind: LayerKind::Popover,
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts: false,
                hide_on_close: false,
            },
        )
        .unwrap();
    }
    assert_eq!(tree.layers().paint_order().count(), 2);
    tree.detach_subtree(branch).unwrap();
    assert_eq!(tree.parent(branch), None);
    assert_eq!(tree.parent(attached), Some(branch));
    assert!(tree.layers().paint_order().next().is_none());
}

fn child(tree: &mut UiTree, parent: NodeId, bounds: Rect) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_bounds(id, bounds);
    tree.append_child(parent, id).unwrap();
    id
}

fn down(id: PointerId, x: f32, y: f32) -> InputEvent {
    InputEvent::PointerDown {
        id,
        x,
        y,
        button: PointerButton::Primary,
    }
}

fn up(id: PointerId, x: f32, y: f32) -> InputEvent {
    InputEvent::PointerUp {
        id,
        x,
        y,
        button: PointerButton::Primary,
    }
}

#[test]
fn capture_release_cancel_and_removal_never_leak_a_click() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            pointer_events: PointerEvents::BoxNone,
            ..Default::default()
        },
    );
    let a = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let b = child(&mut tree, root, Rect::new(30.0, 0.0, 20.0, 20.0));
    let mouse = PointerId::Mouse;
    let touch = PointerId::Touch(7);
    tree.set_click_action(a, ActionId(1));
    tree.set_click_action(b, ActionId(2));
    tree.set_write_bindings(
        a,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(8),
                commit: CommitPolicy::Change,
            },
        )],
    );

    assert_eq!(
        tree.dispatch_input(root, down(mouse, 5.0, 5.0)).target,
        Some(a)
    );
    assert_eq!(
        tree.dispatch_input(root, down(touch, 35.0, 5.0)).target,
        Some(b)
    );
    assert_eq!(tree.pointer_capture(mouse).unwrap().target, a);
    let released = tree.dispatch_input(root, up(mouse, 500.0, 5.0));
    assert!(released.consumed);
    assert_eq!(released.target, Some(a));
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.drain_actions().next().is_none());
    assert!(tree.pseudo_state(b).contains(PseudoState::ACTIVE));
    tree.dispatch_input(root, InputEvent::PointerCancel { id: touch });
    assert!(!tree.pseudo_state(b).contains(PseudoState::ACTIVE));

    let capture = PointerCapture {
        button: PointerButton::Primary,
        id: mouse,
        target: a,
        pointer_lock: true,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    let moved = tree.dispatch_input(
        root,
        InputEvent::PointerMove {
            id: mouse,
            x: 500.0,
            y: 5.0,
            delta: [5.0, 0.0],
        },
    );
    assert_eq!(
        (moved.target, moved.pointer_lock, moved.cursor),
        (Some(a), Some(true), CursorIcon::Grabbing)
    );
    let cancelled = tree.dispatch_input(root, key(KeyCode::Escape, Modifiers::default()));
    assert_eq!(
        (cancelled.consumed, cancelled.pointer_lock),
        (true, Some(false))
    );
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::SetPath { source, phase: EditPhase::Cancel, .. }) if source == a)
    );
    assert!(!tree.pseudo_state(a).contains(PseudoState::HOVERED));

    assert!(tree.capture_pointer(capture));
    assert!(
        tree.dispatch_input(root, InputEvent::WindowFocus(false))
            .consumed
    );
    assert!(tree.pointer_capture(mouse).is_none());
    assert!(tree.capture_pointer(capture));
    tree.remove_subtree(a);
    assert!(tree.pointer_capture(mouse).is_none());
    let response = tree.dispatch_input(root, up(mouse, 500.0, 5.0));
    assert_eq!(response.pointer_lock, Some(false));
    assert!(response.consumed);
}

fn key(key: KeyCode, modifiers: Modifiers) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    }
}

fn character(key: &str) -> KeyStroke {
    KeyStroke {
        physical_key: None,
        key: KeyCode::Character(key.into()),
        modifiers: Modifiers {
            ctrl: true,
            ..Default::default()
        },
    }
}

#[test]
fn focused_editor_accepts_native_text_after_unhandled_key_down() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(root, editor).unwrap();
    let plain = || key(KeyCode::Character("7".into()), Modifiers::default());
    let option = || {
        key(
            KeyCode::Character("7".into()),
            Modifiers {
                alt: true,
                ..Default::default()
            },
        )
    };
    let route = |tree: &mut UiTree, event| {
        let response = tree.dispatch_input(root, event);
        (response.consumed, response.accepts_text)
    };

    assert_eq!(route(&mut tree, plain()), (false, false));
    tree.set_text_input(editor, true);
    tree.set_focus(Some(editor));
    assert_eq!(route(&mut tree, plain()), (true, true));
    assert_eq!(route(&mut tree, option()), (false, true));

    tree.open_layer(
        root,
        Layer {
            root: editor,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    assert_eq!(route(&mut tree, option()), (true, true));
    assert_eq!(
        route(&mut tree, key(KeyCode::Backspace, Modifiers::default())),
        (true, false)
    );
    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "汉".into(),
            selection_utf16: None,
        },
    );
    assert_eq!(route(&mut tree, plain()), (true, false));
    tree.dispatch_input(root, InputEvent::TextCommit("汉".into()));
    tree.set_event_actions(editor, &[("key-down".into(), ActionId(1))]);
    assert_eq!(route(&mut tree, plain()), (true, false));
}

#[test]
fn keymap_uses_scope_priority_chords_and_ime_gate() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outer = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(outer, editor).unwrap();
    tree.set_focus(Some(editor));
    tree.set_text_editing(editor, true);
    for (id, context) in [(outer, "panel"), (editor, "editor")] {
        tree.set_key_context(id, Some(ContextTag(context.into())));
    }
    for (context, action) in [
        (None, 1),
        (Some("editor"), 2),
        (Some("panel"), 3),
        (Some("editor"), 4),
    ] {
        assert!(tree.keymap_mut().bind(KeyBinding {
            chord: smallvec::smallvec![character("k"), character("c")],
            context: context.map(|s| ContextTag(s.into())),
            action: ActionId(action),
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
        }));
    }
    assert!(tree.keymap_mut().bind(KeyBinding {
        chord: smallvec::smallvec![KeyStroke {
            physical_key: None,
            key: KeyCode::Character("x".into()),
            modifiers: Modifiers::default()
        }],
        context: None,
        action: ActionId(5),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
    }));
    fn chord(tree: &mut UiTree, root: NodeId) {
        for ch in ["k", "c"] {
            let response = tree.dispatch_input(
                root,
                InputEvent::KeyDown {
                    stroke: character(ch),
                    repeat: false,
                },
            );
            assert!(response.consumed && !response.accepts_text);
        }
    }
    assert!(
        tree.dispatch_input(
            root,
            InputEvent::ImePreedit {
                text: "你好".into(),
                selection_utf16: Some(0..2)
            }
        )
        .consumed
    );
    chord(&mut tree, root);
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(tree.marked_range_utf16(editor), Some(4..6));
    tree.dispatch_input(root, InputEvent::TextCommit("你好".into()));
    tree.dispatch_input(
        root,
        key(KeyCode::Character("x".into()), Modifiers::default()),
    );
    assert!(tree.drain_actions().next().is_none());
    chord(&mut tree, root);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::Trigger {
            source: editor,
            action: ActionId(4),
            source_kind: ChangeSource::Keyboard
        }]
    );
}

#[test]
fn gamepad_modality_and_modal_shield_are_independent_of_pointer_jitter() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let below = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_focus(Some(below));
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(modal, Rect::new(50.0, 0.0, 50.0, 30.0));
    let a = child(&mut tree, modal, Rect::new(50.0, 0.0, 20.0, 20.0));
    let b = child(&mut tree, modal, Rect::new(75.0, 0.0, 20.0, 20.0));
    tree.open_layer(
        root,
        Layer {
            root: modal,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: true,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(a));
    tree.set_focus(Some(below));
    assert_eq!(tree.focused(), Some(a));
    tree.dispatch_input(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
        },
    );
    assert_eq!(tree.focused(), Some(b));
    assert!(tree.focus_visible());
    tree.keymap_mut().bind(KeyBinding {
        chord: smallvec::smallvec![character("k")],
        context: None,
        action: ActionId(6),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
    });
    tree.dispatch_input(
        root,
        InputEvent::KeyDown {
            stroke: character("k"),
            repeat: false,
        },
    );
    assert!(tree.drain_actions().next().is_none());
    tree.dispatch_input(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
        },
    );
    tree.dispatch_input(root, key(KeyCode::Modifier, Modifiers::default()));
    for (x, dx) in [(80.0, 2.0), (82.0, 2.0)] {
        tree.dispatch_input(
            root,
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                x,
                y: 5.0,
                delta: [dx, 0.0],
            },
        );
    }
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Gamepad);
    assert!(!tree.pseudo_state(b).contains(PseudoState::HOVERED));
    tree.dispatch_input(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            x: 83.0,
            y: 5.0,
            delta: [1.0, 0.0],
        },
    );
    assert_eq!(tree.active_input_device(), ActiveInputDevice::Mouse);
    assert!(tree.pseudo_state(b).contains(PseudoState::HOVERED));
    let dismissed = tree.dispatch_input(root, down(PointerId::Mouse, 5.0, 5.0));
    assert!(dismissed.consumed && dismissed.target.is_none());
    assert_eq!(tree.focused(), Some(below));
    let release = tree.dispatch_input(root, up(PointerId::Mouse, 5.0, 5.0));
    assert!(release.consumed && release.target.is_none());
    assert!(tree.drain_actions().next().is_none());
}

#[test]
fn transformed_viewport_hit_uses_fitted_content_and_cues_are_separate() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            pointer_events: PointerEvents::BoxNone,
            ..Default::default()
        },
    );
    let viewport = tree.spawn(
        NodeKind::Viewport {
            texture: TextureId(0),
            uv: fret_render::UvRect::FULL,
            interactive: true,
        },
        NodeStyle::default(),
    );
    tree.append_child(root, viewport).unwrap();
    tree.set_bounds(viewport, Rect::new(0.0, 0.0, 100.0, 100.0));
    tree.set_viewport_content_size(viewport, Some([16.0, 8.0]));
    tree.clear_dirty();
    tree.set_transform(
        viewport,
        Transform2d {
            translate: [100.0, 50.0],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !tree
            .dirty_flags(viewport)
            .intersects(fret_core::DirtyFlags::LAYOUT)
    );
    assert_eq!(tree.hit_test(root, 10.0, 10.0), None);
    assert_eq!(
        tree.dispatch_input(root, down(PointerId::Mouse, 110.0, 60.0))
            .viewport_hit,
        None
    );
    assert_eq!(
        tree.dispatch_input(root, down(PointerId::Mouse, 110.0, 95.0))
            .viewport_hit,
        Some((viewport, [10.0, 20.0]))
    );
    assert_eq!(tree.focused(), Some(viewport));

    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    for trigger in [
        CueTrigger::Hover,
        CueTrigger::Focus,
        CueTrigger::Click,
        CueTrigger::Disabled,
    ] {
        tree.set_cue(
            button,
            trigger,
            Some(CueSpec {
                cue: CueId("hud.feedback".into()),
                haptic: HapticKind::Light,
            }),
        );
    }
    tree.dispatch_input(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            x: 5.0,
            y: 5.0,
            delta: [1.0, 0.0],
        },
    );
    tree.dispatch_input(root, down(PointerId::Mouse, 5.0, 5.0));
    tree.set_input_seat(3);
    tree.dispatch_input(root, up(PointerId::Mouse, 5.0, 5.0));
    tree.set_pseudo_state(button, PseudoState::DISABLED, true);
    tree.dispatch_input(root, down(PointerId::Mouse, 5.0, 5.0));
    assert!(tree.drain_actions().next().is_none());
    let cues = tree.drain_cues();
    assert_eq!(
        cues.iter().map(|cue| cue.trigger).collect::<Vec<_>>(),
        [
            CueTrigger::Hover,
            CueTrigger::Focus,
            CueTrigger::Click,
            CueTrigger::Disabled
        ]
    );
    assert_eq!((cues[0].seat, cues[1].seat, cues[2].seat), (0, 0, 3));
    assert_eq!(cues[2].screen_pos, [5.0, 5.0]);
}

#[test]
fn layer_changes_clear_old_hover_chains_and_suppress_closed_capture_releases() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let menu = child(&mut tree, root, Rect::new(0.0, 0.0, 30.0, 30.0));
    let target = child(&mut tree, menu, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_click_action(target, ActionId(8));
    let id = PointerId::Mouse;
    tree.dispatch_input(
        root,
        InputEvent::PointerMove {
            id,
            x: 5.0,
            y: 5.0,
            delta: [5.0, 0.0],
        },
    );
    assert!(tree.pseudo_state(root).contains(PseudoState::HOVERED));
    tree.open_layer(
        root,
        Layer {
            root: menu,
            kind: LayerKind::Menu,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: true,
            block_shortcuts: false,
            hide_on_close: false,
        },
    )
    .unwrap();
    assert!(!tree.pseudo_state(root).contains(PseudoState::HOVERED));
    tree.dispatch_input(root, down(id, 5.0, 5.0));
    assert_eq!(
        tree.pointer_capture(id).map(|capture| capture.target),
        Some(target)
    );
    tree.close_layer(menu);
    let release = tree.dispatch_input(root, up(id, 5.0, 5.0));
    assert!(release.consumed && release.target.is_none());
    assert!(tree.pointer_capture(id).is_none());
    assert!(tree.drain_actions().next().is_none());

    let below = child(&mut tree, root, Rect::new(70.0, 0.0, 20.0, 20.0));
    tree.dispatch_input(root, down(id, 75.0, 5.0));
    assert_eq!(
        tree.pointer_capture(id).map(|capture| capture.target),
        Some(below)
    );
    tree.open_layer(
        root,
        Layer {
            root: menu,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    tree.dispatch_input(
        root,
        InputEvent::PointerMove {
            id,
            x: 75.0,
            y: 5.0,
            delta: [0.0; 2],
        },
    );
    assert!(tree.pointer_capture(id).is_none());
    tree.close_layer(menu);
    let release = tree.dispatch_input(root, up(id, 105.0, 5.0));
    assert!(release.consumed && release.target.is_none());
}

#[test]
fn viewport_children_capture_click_and_keep_hover_after_matching_release() {
    let mut tree = UiTree::new();
    let viewport = tree.spawn(
        NodeKind::Viewport {
            texture: TextureId(0),
            uv: fret_render::UvRect::FULL,
            interactive: true,
        },
        NodeStyle::default(),
    );
    tree.set_bounds(viewport, Rect::new(0.0, 0.0, 100.0, 100.0));
    let button = child(&mut tree, viewport, Rect::new(0.0, 0.0, 30.0, 30.0));
    tree.set_click_action(button, ActionId(1));
    let mouse = PointerId::Mouse;
    let press = tree.dispatch_input(viewport, down(mouse, 5.0, 5.0));
    assert_eq!(
        (press.target, press.viewport_hit, press.cursor),
        (Some(button), None, CursorIcon::Pointer)
    );
    tree.dispatch_input(
        viewport,
        InputEvent::PointerUp {
            id: mouse,
            x: 5.0,
            y: 5.0,
            button: PointerButton::Secondary,
        },
    );
    assert_eq!(tree.pointer_capture(mouse).unwrap().target, button);
    assert!(tree.pseudo_state(button).contains(PseudoState::ACTIVE));
    tree.dispatch_input(viewport, up(mouse, 5.0, 5.0));
    assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    assert!(!tree.pseudo_state(button).contains(PseudoState::ACTIVE));
    assert!(matches!(
        tree.drain_actions().next(),
        Some(UiAction::Trigger {
            action: ActionId(1),
            ..
        })
    ));
}

#[test]
fn modal_shield_cancels_capture_without_routing_to_overlay() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let below = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let overlay = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, overlay, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_event_actions(
        button,
        &[
            ("pointer-move".into(), ActionId(1)),
            ("wheel".into(), ActionId(2)),
        ],
    );
    let id = PointerId::Mouse;
    let motion = InputEvent::PointerMove {
        id,
        x: 5.0,
        y: 5.0,
        delta: [5.0, 0.0],
    };
    tree.dispatch_input(root, down(id, 5.0, 5.0));
    tree.open_layer(
        root,
        Layer {
            root: overlay,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    let wheel = InputEvent::Wheel {
        id,
        x: 5.0,
        y: 5.0,
        delta: [0.0, 8.0],
    };
    for event in [motion.clone(), wheel, motion.clone(), up(id, 5.0, 5.0)] {
        let response = tree.dispatch_input(root, event);
        assert!(response.consumed && response.target.is_none());
        assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
    }
    assert!(tree.drain_actions().next().is_none());
    assert_eq!(
        tree.dispatch_input(root, motion.clone()).target,
        Some(button)
    );
    tree.close_layer(overlay);
    let capture = PointerCapture {
        id,
        button: PointerButton::Primary,
        target: below,
        pointer_lock: false,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    tree.dispatch_input(root, key(KeyCode::Escape, Modifiers::default()));
    assert_eq!(
        tree.dispatch_input(root, motion.clone()).target,
        Some(below)
    );
    assert!(tree.capture_pointer(capture));
    assert_eq!(
        tree.dispatch_input(root, up(id, 5.0, 5.0)).target,
        Some(below)
    );

    tree.dispatch_input(root, down(id, 5.0, 5.0));
    tree.dispatch_input(root, key(KeyCode::Escape, Modifiers::default()));
    let secondary = tree.dispatch_input(
        root,
        InputEvent::PointerUp {
            id,
            x: 5.0,
            y: 5.0,
            button: PointerButton::Secondary,
        },
    );
    assert_eq!(secondary.target, Some(below));
    assert!(tree.dispatch_input(root, motion.clone()).target.is_none());
    assert!(tree.capture_pointer(capture));
    assert_eq!(
        tree.dispatch_input(root, motion.clone()).target,
        Some(below)
    );
    assert_eq!(
        tree.dispatch_input(root, up(id, 5.0, 5.0)).target,
        Some(below)
    );
    assert_eq!(tree.dispatch_input(root, motion).target, Some(below));
}

#[test]
fn empty_preedit_and_aborted_chord_allow_edit_keys_inside_modal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let input = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(modal, input).unwrap();
    tree.open_layer(
        root,
        Layer {
            root: modal,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    tree.set_text_editing(input, true);
    tree.set_event_actions(
        input,
        &[
            ("key-down".into(), ActionId(1)),
            ("cancel".into(), ActionId(2)),
        ],
    );
    tree.set_key_context(input, Some(ContextTag("edit".into())));
    tree.keymap_mut().bind(KeyBinding {
        chord: smallvec::smallvec![character("k"), character("c")],
        context: Some(ContextTag("edit".into())),
        action: ActionId(3),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
    });
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer {
            root: popup,
            kind: LayerKind::Popover,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: true,
            block_shortcuts: false,
            hide_on_close: false,
        },
    )
    .unwrap();
    tree.dispatch_input(
        root,
        InputEvent::KeyDown {
            stroke: character("k"),
            repeat: false,
        },
    );
    tree.dispatch_input(root, key(KeyCode::Escape, Modifiers::default()));
    assert!(tree.layers().contains(popup));
    assert!(tree.drain_actions().next().is_none());
    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "汉".into(),
            selection_utf16: None,
        },
    );
    assert_eq!(tree.marked_range_utf16(input), Some(0..1));
    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "".into(),
            selection_utf16: Some(0..0),
        },
    );
    assert!(tree.marked_range_utf16(input).is_none());
    tree.dispatch_input(root, key(KeyCode::Backspace, Modifiers::default()));
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { source, action: ActionId(1), .. }) if source == input)
    );
}

#[test]
fn ray_epsilon_is_relative_to_basis_and_near_singular_affines_do_not_hit() {
    let ray = Ray3 {
        origin: [0.0; 3],
        dir: [0.0, 0.0, -1.0],
    };
    let quad = WorldUiQuad {
        origin: [0.0, 0.0, -2.0],
        right: [0.0001, 0.0, 0.0],
        down: [0.0, -0.0001, 0.0],
        width_px: 200.0,
        height_px: 100.0,
        pixels_per_unit: 100.0,
    };
    let hit = ray_plane_to_ui_point(ray, quad).unwrap();
    assert_eq!([hit.x, hit.y], [100.0, 50.0]);
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_bounds(root, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_transform(
        root,
        Transform2d {
            scale: [1.0e-4; 2],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tree.hit_test(root, 10.0, 10.0), None);
    tree.style_mut(root, |style| style.clip_children = true)
        .unwrap();
    tree.set_transform(
        root,
        Transform2d {
            scale: [2_000.0; 2],
            ..Default::default()
        },
    )
    .unwrap();
    assert!((tree.visual_bounds(root).unwrap().width - 40_000.0).abs() < 0.01);
    assert_eq!(tree.hit_test(root, 10.0, 10.0), Some(root));
}

#[test]
fn releasing_a_capture_rehits_non_touch_hover_without_activating_either_node() {
    for id in [
        PointerId::Mouse,
        PointerId::Pen(2),
        PointerId::Ray(3),
        PointerId::Touch(4),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let first = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
        let second = child(&mut tree, root, Rect::new(20.0, 0.0, 20.0, 20.0));
        tree.set_click_action(first, ActionId(1));
        tree.set_click_action(second, ActionId(2));
        tree.dispatch_input(root, down(id, 5.0, 5.0));
        tree.dispatch_input(
            root,
            InputEvent::PointerMove {
                id,
                x: 25.0,
                y: 5.0,
                delta: [20.0, 0.0],
            },
        );
        assert!(tree.pseudo_state(first).contains(PseudoState::HOVERED));
        assert_eq!(
            tree.dispatch_input(root, up(id, 25.0, 5.0)).target,
            Some(first)
        );
        assert!(!tree.pseudo_state(first).contains(PseudoState::HOVERED));
        assert_eq!(
            tree.pseudo_state(second).contains(PseudoState::HOVERED),
            !matches!(id, PointerId::Touch(_))
        );
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn pointer_leave_clears_only_that_pointer_without_releasing_capture() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = child(&mut tree, root, Rect::new(0.0, 0.0, 20.0, 20.0));
    let second = child(&mut tree, root, Rect::new(20.0, 0.0, 20.0, 20.0));
    let pen = PointerId::Pen(1);
    let touch = PointerId::Touch(2);
    tree.dispatch_input(root, down(pen, 10.0, 5.0));
    for (id, x) in [(pen, 10.0), (touch, 30.0)] {
        tree.dispatch_input(
            root,
            InputEvent::PointerMove {
                id,
                x,
                y: 5.0,
                delta: [3.0, 0.0],
            },
        );
    }
    let hovered = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::HOVERED);
    assert!(hovered(&tree, first));
    assert!(hovered(&tree, second));
    tree.dispatch_input(root, InputEvent::PointerLeave { id: pen });
    assert!(!hovered(&tree, first));
    assert!(hovered(&tree, second));
    assert!(hovered(&tree, root));
    assert_eq!(tree.pointer_capture(pen).unwrap().target, first);
    assert_eq!(
        tree.dispatch_input(root, up(pen, 30.0, 5.0)).target,
        Some(first)
    );
    tree.dispatch_input(root, InputEvent::PointerLeave { id: pen });
    tree.dispatch_input(root, InputEvent::PointerLeave { id: touch });
    assert!(!hovered(&tree, second));
    assert!(!hovered(&tree, root));
}

#[test]
fn detaching_an_editor_retires_its_focus_clipboard_ime_and_capture() {
    use fret_core::{behaviors::Interaction, input::PointerCapture};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(
        NodeKind::Text("ABC".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, true);
    tree.set_click_action(editor, ActionId(45));
    tree.set_focus(Some(editor));
    assert!(tree.set_text_selection_utf16(editor, [0, 3]));
    assert_eq!(tree.copy_selection(root), Some("ABC"));
    let mouse = PointerId::Mouse;
    assert!(tree.capture_pointer(PointerCapture {
        id: mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    tree.detach_subtree(editor).unwrap();
    assert!(tree.focused().is_none());
    assert!(tree.pointer_capture(mouse).is_none());
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.can_interact_in(root, editor, Interaction::Edit));
    // Even explicit focus on a separate layout root must not route input from this root.
    tree.set_focus(Some(editor));
    assert!(tree.ime_query(root).is_none());
    assert!(tree.copy_selection(root).is_none());
    for event in [
        InputEvent::TextCommit("lost".into()),
        InputEvent::ImePreedit {
            text: "失".into(),
            selection_utf16: None,
        },
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
        },
    ] {
        assert_eq!(tree.dispatch_input(root, event).target, None);
    }
    assert!(tree.pending_actions().is_empty());
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("ABC".into())));
}

#[test]
fn moving_a_hovered_editor_out_of_a_modal_clears_old_ancestors_and_recovers_focus() {
    use fret_core::{
        behaviors::{Layer, LayerKind},
        input::PointerPhase,
    };
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let focusable = NodeStyle {
        focusable: true,
        ..Default::default()
    };
    let editor = tree.spawn(NodeKind::Text("old".into()), focusable.clone());
    let fallback = tree.spawn(NodeKind::Box, focusable);
    tree.append_child(modal, fallback).unwrap();
    tree.append_child(modal, branch).unwrap();
    tree.append_child(branch, editor).unwrap();
    for id in [modal, branch, editor] {
        tree.set_bounds(id, Rect::new(0.0, 0.0, 40.0, 40.0));
    }
    tree.set_text_input(editor, true);
    tree.open_layer(
        root,
        Layer {
            root: modal,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    tree.set_focus(Some(editor));
    tree.dispatch_input(
        root,
        PointerPhase::Move([12.0, 0.0]).at(PointerId::Mouse, [8.0, 8.0]),
    );
    assert!(tree.pseudo_state(branch).contains(PseudoState::HOVERED));
    tree.append_child(root, editor).unwrap();
    assert!(!tree.pseudo_state(branch).contains(PseudoState::HOVERED));
    assert_eq!(tree.focused(), Some(fallback));
    assert!(!tree.is_text_editing(editor));
}

#[test]
fn rotated_child_clip_uses_the_containers_local_rectangle() {
    use fret_core::Transform2d;
    let mut tree = UiTree::new();
    let clip = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            clip_children: true,
            ..Default::default()
        },
    );
    let child = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(clip, child).unwrap();
    tree.set_bounds(clip, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_bounds(child, Rect::new(-20.0, -20.0, 60.0, 60.0));
    tree.set_transform(
        clip,
        Transform2d {
            rotation: std::f32::consts::FRAC_PI_4,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tree.hit_test(clip, 10.0, 10.0), Some(child));
    assert!(tree.visual_bounds(clip).unwrap().contains(-3.0, -3.0));
    assert_eq!(tree.hit_test(clip, -3.0, -3.0), None);
}

#[test]
fn menu_over_modal_receives_keys_and_blurs_its_editor_on_background_click() {
    use fret_core::input::PointerPhase;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let menu = tree.spawn(NodeKind::Box, NodeStyle::default());
    let focusable = NodeStyle {
        focusable: true,
        ..Default::default()
    };
    let button = tree.spawn(NodeKind::Box, focusable.clone());
    let editor = tree.spawn(NodeKind::Text("draft".into()), focusable);
    tree.append_child(menu, editor).unwrap();
    tree.append_child(menu, button).unwrap();
    tree.set_bounds(menu, Rect::new(0.0, 0.0, 100.0, 100.0));
    tree.set_bounds(editor, Rect::new(0.0, 0.0, 50.0, 20.0));
    tree.set_bounds(button, Rect::new(0.0, 40.0, 50.0, 20.0));
    tree.set_text_input(editor, true);
    tree.set_click_action(button, ActionId(78));
    for (layer, kind, block_shortcuts) in [
        (modal, LayerKind::Modal, true),
        (menu, LayerKind::Menu, false),
    ] {
        tree.open_layer(
            root,
            Layer {
                root: layer,
                kind,
                anchor: None,
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts,
                hide_on_close: false,
            },
        )
        .unwrap();
    }
    tree.set_focus(Some(editor));
    assert!(tree.is_text_editing(editor));
    tree.dispatch_input(
        root,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [80.0, 80.0]),
    );
    tree.dispatch_input(
        root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [80.0, 80.0]),
    );
    assert!(!tree.is_text_editing(editor));
    tree.set_focus(Some(button));
    assert!(
        tree.dispatch_input(
            root,
            InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad
            }
        )
        .consumed
    );
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { action: ActionId(78), source, .. }) if source == button)
    );
}

#[test]
fn hiding_disabling_or_covering_a_branch_releases_pointer_lock_immediately() {
    use fret_core::{input::PointerPhase, layout::Display};
    for change in 0..3 {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let button = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.append_child(root, button).unwrap();
        for id in [root, button] {
            tree.set_bounds(id, Rect::new(0.0, 0.0, 40.0, 40.0));
        }
        let mouse = PointerId::Mouse;
        tree.dispatch_input(root, PointerPhase::Move([8.0, 0.0]).at(mouse, [8.0, 8.0]));
        assert!(tree.pseudo_state(button).contains(PseudoState::HOVERED));
        assert!(tree.capture_pointer(PointerCapture {
            id: mouse,
            target: button,
            button: PointerButton::Primary,
            pointer_lock: true,
            cancel_on_escape: true
        }));
        assert_eq!(tree.take_pointer_lock_request(), Some(true));
        match change {
            0 => tree
                .style_mut(root, |style| style.display = Display::None)
                .unwrap(),
            1 => tree.set_pseudo_state(root, PseudoState::DISABLED, true),
            _ => {
                let layer = tree.spawn(NodeKind::Box, NodeStyle::default());
                tree.open_layer(
                    root,
                    Layer {
                        root: layer,
                        kind: LayerKind::Modal,
                        anchor: None,
                        parent_layer: None,
                        placement: None,
                        click_through_dismiss: false,
                        light_dismiss: false,
                        block_shortcuts: true,
                        hide_on_close: false,
                    },
                )
                .unwrap();
            }
        }
        assert_eq!(tree.take_pointer_lock_request(), Some(false));
        assert!(tree.pointer_capture(mouse).is_none());
        assert!(!tree.pseudo_state(button).contains(PseudoState::HOVERED));
    }
}

#[test]
fn closed_layer_does_not_restore_its_return_editor_after_it_leaves_the_surface() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(NodeKind::Text("opener".into()), NodeStyle::default());
    tree.append_child(root, editor).unwrap();
    tree.set_text_input(editor, true);
    assert!(tree.set_focus_in(root, editor));
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer {
            root: popup,
            kind: LayerKind::Modal,
            anchor: None,
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: true,
            hide_on_close: false,
        },
    )
    .unwrap();
    let stash = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(stash, editor).unwrap();
    assert!(tree.close_layer(popup));
    assert_eq!(tree.focused(), None);
    assert!(!tree.is_text_editing(editor));
}

#[test]
fn reparenting_to_a_detached_container_retires_capture_editing_and_focus() {
    use fret_core::input::PointerPhase;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let branch = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = tree.spawn(NodeKind::Text("original".into()), NodeStyle::default());
    tree.append_child(root, branch).unwrap();
    tree.append_child(branch, editor).unwrap();
    for id in [root, branch, editor] {
        tree.set_bounds(id, Rect::new(0.0, 0.0, 30.0, 30.0));
    }
    tree.set_text_input(editor, true);
    let mouse = PointerId::Mouse;
    tree.dispatch_input(root, PointerPhase::Move([9.0, 0.0]).at(mouse, [10.0, 10.0]));
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.capture_pointer(PointerCapture {
        id: mouse,
        target: editor,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "仮".into(),
            selection_utf16: None,
        },
    );
    assert!(tree.marked_range_utf16(editor).is_some());
    let stash = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(stash, branch).unwrap();
    assert_eq!(tree.focused(), None);
    assert_eq!(tree.pointer_capture(mouse), None);
    assert_eq!(tree.take_pointer_lock_request(), Some(false));
    assert!(!tree.is_text_editing(editor));
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("original".into())));
    tree.set_focus(Some(editor));
    assert_eq!(tree.focused(), None);
}

#[test]
fn detached_layer_cannot_bypass_an_unavailable_surface_or_paint_its_caret() {
    use fret_core::{
        paint::extract_draw_list,
        semantics::{SemanticsFlags as F, SemanticsNode},
        text::TextLayoutCache,
    };
    use fret_render::{DrawCmd, DrawList};
    for flag in [F::HIDDEN, F::DISABLED] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editor = tree.spawn(
            NodeKind::Text("draft".into()),
            NodeStyle {
                focusable: true,
                ..Default::default()
            },
        );
        tree.append_child(popup, editor).unwrap();
        tree.set_bounds(editor, Rect::new(0.0, 0.0, 80.0, 24.0));
        tree.set_text_input(editor, true);
        tree.set_text_editing(editor, true);
        assert!(tree.is_text_editing(editor));
        tree.set_semantics(
            root,
            Some(SemanticsNode {
                flags: flag,
                ..Default::default()
            }),
        );
        tree.open_layer(
            root,
            Layer {
                root: popup,
                kind: LayerKind::Modal,
                anchor: None,
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts: true,
                hide_on_close: false,
            },
        )
        .unwrap();
        let mut cache = TextLayoutCache::new();
        let mut draw = DrawList::new();
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut draw);
        assert!(
            !draw
                .commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. }))
        );
        tree.cancel_text_editing(editor);
        tree.set_focus(Some(editor));
        tree.set_text_editing(editor, true);
        assert_eq!(tree.focused(), None);
        assert!(!tree.is_text_editing(editor));
        assert!(!tree.capture_pointer(PointerCapture {
            id: PointerId::Mouse,
            target: editor,
            button: PointerButton::Primary,
            pointer_lock: false,
            cancel_on_escape: false,
        }));
        tree.set_semantics(root, None);
        assert!(tree.set_focus_in(root, editor));
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut draw);
        assert!(
            draw.commands()
                .iter()
                .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { .. }))
        );
    }
}

#[test]
fn active_popover_editor_wants_keys_above_an_unavailable_modal_and_keeps_its_trap() {
    use fret_core::behaviors::FocusScope;
    use fret_core::semantics::{SemanticsFlags as F, SemanticsNode};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    let behind = child(&mut tree, modal, Rect::new(50.0, 50.0, 20.0, 20.0));
    tree.set_semantics(
        modal,
        Some(SemanticsNode {
            flags: F::DISABLED,
            ..Default::default()
        }),
    );
    let popover = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trap = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(popover, trap).unwrap();
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(trap, editor).unwrap();
    tree.set_text_input(editor, true);
    let other = child(&mut tree, trap, Rect::new(0.0, 20.0, 20.0, 20.0));
    let outside = child(&mut tree, popover, Rect::new(20.0, 0.0, 20.0, 20.0));
    tree.set_focus_scope(
        trap,
        FocusScope {
            trap: true,
            ..Default::default()
        },
    );
    for (id, kind) in [(modal, LayerKind::Modal), (popover, LayerKind::Popover)] {
        tree.open_layer(
            root,
            Layer {
                root: id,
                kind,
                anchor: None,
                parent_layer: None,
                placement: None,
                click_through_dismiss: false,
                light_dismiss: false,
                block_shortcuts: false,
                hide_on_close: false,
            },
        )
        .unwrap();
    }
    assert!(!tree.wants_keyboard(root));
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.is_text_editing(editor) && tree.wants_keyboard(root));
    tree.set_semantics(modal, None);
    assert!(!tree.set_focus_in(root, behind));
    assert!(!tree.set_focus_in(root, outside));
    for expected in [other, editor] {
        tree.dispatch_input(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke {
                    physical_key: None,
                    key: KeyCode::Tab,
                    modifiers: Modifiers::default(),
                },
                repeat: false,
            },
        );
        assert_eq!(tree.focused(), Some(expected));
    }
}

#[test]
fn passive_hud_wheel_and_non_primary_buttons_pass_through_without_blurring() {
    use fret_core::input::PointerPhase;
    use fret_core::layout::{FlexDirection, Length, Overflow, Size, ViewportMetrics, layout_tree};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            flex_direction: FlexDirection::Column,
            ..Default::default()
        },
    );
    let text = tree.spawn(
        NodeKind::Text("HUD".into()),
        NodeStyle {
            width: Length::Px(90.0),
            height: Length::Px(20.0),
            ..Default::default()
        },
    );
    let editor = tree.spawn(
        NodeKind::Text("edit".into()),
        NodeStyle {
            height: Length::Px(20.0),
            focusable: true,
            ..Default::default()
        },
    );
    let scroll = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(90.0),
            height: Length::Px(20.0),
            overflow: Overflow::Scroll,
            flex_direction: FlexDirection::Column,
            ..Default::default()
        },
    );
    let rows = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            height: Length::Px(40.0),
            flex_shrink: 0.0,
            ..Default::default()
        },
    );
    for id in [text, editor, scroll] {
        tree.append_child(root, id).unwrap();
    }
    tree.append_child(scroll, rows).unwrap();
    tree.set_text_input(editor, true);
    tree.set_focus(Some(editor));
    layout_tree(
        &mut tree,
        ViewportMetrics::new((120.0, 90.0)),
        |_, _, _, _, _| Size::ZERO,
    );
    let mouse = PointerId::Mouse;
    let wheel = |y| PointerPhase::Wheel([0.0, 20.0]).at(mouse, [5.0, y]);
    let passive = tree.dispatch_input(root, wheel(5.0));
    assert_eq!(passive.target, Some(text));
    assert!(!passive.consumed);
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            assert!(
                !tree
                    .dispatch_input(root, phase.at(mouse, [5.0, 5.0]))
                    .consumed
            );
            assert_eq!(tree.focused(), Some(editor));
        }
    }
    assert!(tree.dispatch_input(root, wheel(45.0)).consumed);
    assert_eq!(tree.scroll_offset(scroll), [0.0, 20.0]);
    assert!(!tree.dispatch_input(root, wheel(45.0)).consumed);
    tree.set_event_actions(
        text,
        &[
            ("wheel".into(), ActionId(1)),
            ("context-menu".into(), ActionId(2)),
        ],
    );
    assert!(tree.dispatch_input(root, wheel(5.0)).consumed);
    assert!(
        tree.dispatch_input(
            root,
            PointerPhase::Down(PointerButton::Secondary).at(mouse, [5.0, 5.0])
        )
        .consumed
    );
    assert!(matches!(
        tree.pending_actions(),
        [
            UiAction::Trigger {
                action: ActionId(1),
                ..
            },
            UiAction::Trigger {
                action: ActionId(2),
                ..
            }
        ]
    ));
    assert_eq!(tree.focused(), Some(editor));
    tree.set_text_editing(editor, false);
    tree.dispatch_input(
        root,
        PointerPhase::Down(PointerButton::Primary).at(mouse, [5.0, 5.0]),
    );
    assert_eq!(tree.focused(), None);
}

#[test]
fn composite_press_can_release_on_a_sibling_with_the_same_activation_owner() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let button = child(&mut tree, root, Rect::new(0.0, 0.0, 60.0, 20.0));
    let icon = tree.spawn(NodeKind::Box, NodeStyle::default());
    let label = tree.spawn(NodeKind::Text("label".into()), NodeStyle::default());
    tree.append_child(button, icon).unwrap();
    tree.append_child(button, label).unwrap();
    tree.set_bounds(icon, Rect::new(0.0, 0.0, 20.0, 20.0));
    tree.set_bounds(label, Rect::new(25.0, 0.0, 30.0, 20.0));
    tree.set_click_action(button, ActionId(35));
    let active = |tree: &UiTree, id| tree.pseudo_state(id).contains(PseudoState::ACTIVE);
    let mouse = PointerId::Mouse;
    tree.dispatch_input(root, down(mouse, 9.0, 5.0));
    assert!(active(&tree, icon) && active(&tree, button));
    assert!(!active(&tree, root) && !active(&tree, label));
    let released = tree.dispatch_input(root, up(mouse, 35.0, 5.0));
    assert!(released.consumed);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(35), .. }] if *source == button)
    );
    assert!(!active(&tree, icon) && !active(&tree, button));
}

#[test]
fn arrows_in_interactive_viewports_preserve_focus_until_explicit_navigation() {
    use fret_render::UvRect;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let viewport = tree.spawn(
        NodeKind::Viewport {
            texture: TextureId(8),
            uv: UvRect::FULL,
            interactive: true,
        },
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.append_child(root, viewport).unwrap();
    tree.set_bounds(viewport, Rect::new(0.0, 0.0, 20.0, 20.0));
    let button = child(&mut tree, root, Rect::new(40.0, 0.0, 20.0, 20.0));
    let key = |key| InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
            modifiers: Modifiers::default(),
        },
        repeat: false,
    };
    tree.dispatch_input(root, down(PointerId::Mouse, 5.0, 5.0));
    assert!(tree.wants_keyboard(root));
    let arrow = tree.dispatch_input(root, key(KeyCode::Arrow(NavDirection::Right)));
    assert!(!arrow.consumed);
    assert_eq!(arrow.target, Some(viewport));
    assert_eq!(tree.input_navigation(), None);
    assert!(tree.dispatch_input(root, key(KeyCode::Tab)).consumed);
    assert_eq!(tree.focused(), Some(button));
    assert!(tree.set_focus_in(root, viewport));
    assert!(tree.dispatch_input(root, key(KeyCode::Escape)).consumed);
    assert_eq!(tree.focused(), None);
}
