#![cfg(not(target_arch = "wasm32"))]

use fret_base::BaseRuntime;
use fret_core::input::{KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers};
use fret_core::{
    ActionId, ChangeSource, EventKind, InputEvent, InputResponse, NodeKind, NodeStyle, UiAction,
    UiTree,
};
use fret_host::session::NativeKey;
use fret_render::Rect;
use winit::{
    event::ElementState,
    keyboard::{Key, NamedKey},
};

#[test]
fn native_keys_type_printable_text_after_commands_and_outside_preedit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    let mut controls = BaseRuntime::default();
    let mut store = fret_data::DataStore::new();
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let shortcut = ActionId(1);
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke {
            physical_key: None,
            key: KeyCode::Character("k".into()),
            modifiers: Modifiers::default(),
        }),
        context: None,
        action: shortcut,
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
        route: Default::default(),
    });

    let plain = Modifiers::default();
    let mut route = |tree: &mut UiTree, key: Key, text: &str, modifiers, is_synthetic, state| {
        NativeKey {
            key_without_modifiers: None,
            physical_key: None,
            right_alt: false,
            key: &key,
            state,
            repeat: false,
            text: Some(text),
            modifiers,
            is_synthetic,
        }
        .dispatch(|event| controls.dispatch(tree, &mut store, root, event, Default::default()));
    };
    let mut press = |tree: &mut UiTree, key, text, modifiers| {
        route(tree, key, text, modifiers, false, ElementState::Pressed);
    };
    for text in ["a", "7", "!", "\u{7f}?"] {
        press(&mut tree, Key::Character(text.into()), text, plain);
    }
    press(&mut tree, Key::Character("k".into()), "k", plain);
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { action, .. }) if action == shortcut)
    );
    for modifiers in [
        Modifiers {
            ctrl: true,
            ..plain
        },
        Modifiers {
            meta: true,
            ..plain
        },
    ] {
        press(&mut tree, Key::Character("x".into()), "x", modifiers);
    }
    press(&mut tree, Key::Character(" ".into()), " ", plain);
    press(
        &mut tree,
        Key::Character("A".into()),
        "A",
        Modifiers {
            shift: true,
            ..plain
        },
    );
    press(&mut tree, Key::Named(NamedKey::Backspace), "\x08", plain);
    press(&mut tree, Key::Named(NamedKey::Enter), "\r", plain);
    press(&mut tree, Key::Named(NamedKey::Tab), "\t", plain);
    tree.set_focus(None);
    tree.set_focus(Some(root));
    press(&mut tree, Key::Dead(Some('´')), "´", plain);
    press(&mut tree, Key::Character("".into()), "", plain);
    press(&mut tree, Key::Character("é".into()), "é", plain);
    // Some layouts report AltGr text with no shortcut modifiers.
    press(&mut tree, Key::Character("@".into()), "@", plain);
    let prefix = "a7!? é@";
    assert_eq!(tree.text_edit(root).unwrap().draft(), prefix);

    route(
        &mut tree,
        Key::Character("x".into()),
        "x",
        plain,
        false,
        ElementState::Released,
    );
    route(
        &mut tree,
        Key::Character("k".into()),
        "k",
        plain,
        true,
        ElementState::Pressed,
    );
    assert!(tree.drain_actions().next().is_none());
    let _ = tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "ni".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(2, 2)),
        },
        Default::default(),
    );
    route(
        &mut tree,
        Key::Character("i".into()),
        "i",
        plain,
        false,
        ElementState::Pressed,
    );
    assert_eq!(tree.text_edit(root).unwrap().draft(), format!("{prefix}ni"));
    let _ = tree.dispatch(
        root,
        InputEvent::TextCommit("你".into()),
        Default::default(),
    );
    tree.set_focus(None);
    route(
        &mut tree,
        Key::Character("x".into()),
        "x",
        plain,
        false,
        ElementState::Pressed,
    );
    assert_eq!(tree.text_edit(root).unwrap().draft(), format!("{prefix}你"));
}

#[test]
fn synthetic_and_dead_keys_never_enter_the_host_dispatcher() {
    for (key, is_synthetic, text) in [
        (Key::Character("x".into()), true, "x"),
        (Key::Named(NamedKey::Escape), true, ""),
        (Key::Dead(Some('´')), false, "´"),
        (Key::Character("".into()), false, ""),
    ] {
        for state in [ElementState::Pressed, ElementState::Released] {
            NativeKey {
                key_without_modifiers: None,
                physical_key: None,
                right_alt: false,
                key: &key,
                state,
                repeat: false,
                text: Some(text),
                modifiers: Modifiers::default(),
                is_synthetic,
            }
            .dispatch(|event| -> InputResponse { panic!("unexpected {event:?}") });
        }
    }
}

#[test]
fn physical_primary_shortcuts_work_on_non_latin_layouts_and_shift_case_matches() {
    use fret_core::PhysicalKey;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut bind = |key, action| {
        tree.keymap_mut().bind(KeyBinding {
            when: None,
            args: None,
            chord: KeyChord::single(key),
            context: None,
            action: ActionId(action),
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
            route: Default::default(),
        });
    };
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Default::default()
    };
    bind(
        KeyStroke::logical(KeyCode::Character("z".into()), ctrl_shift),
        1,
    );
    for (letter, action) in [(b'c', 2), (b'v', 3), (b'a', 4), (b'z', 5)] {
        bind(
            KeyStroke::physical(PhysicalKey::from_ascii(letter).unwrap(), Modifiers::PRIMARY),
            action,
        );
    }
    let mut press = |text: &str, physical_key, modifiers| {
        NativeKey {
            key: &Key::Character(text.into()),
            key_without_modifiers: None,
            physical_key,
            state: ElementState::Pressed,
            repeat: false,
            text: Some(text),
            modifiers,
            right_alt: false,
            is_synthetic: false,
        }
        .dispatch(|event| tree.dispatch(root, event, Default::default()));
    };
    press("Z", None, ctrl_shift);
    for (logical, letter) in [("с", b'c'), ("м", b'v'), ("ф", b'a'), ("я", b'z')] {
        press(logical, PhysicalKey::from_ascii(letter), Modifiers::PRIMARY);
    }
    assert_eq!(
        tree.drain_actions()
            .map(|action| match action {
                UiAction::Trigger { action, .. } => action.0,
                other => panic!("unexpected action {other:?}"),
            })
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
}

#[test]
fn modified_dead_key_uses_unmodified_ascii_for_shortcuts_without_committing() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("typed".into()), NodeStyle::default());
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke::logical(KeyCode::Character("`".into()), ctrl)),
        context: None,
        action: ActionId(7),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
        route: Default::default(),
    });
    NativeKey {
        key: &Key::Dead(Some('ˋ')),
        key_without_modifiers: Some(Key::Character("`".into())),
        physical_key: fret_core::PhysicalKey::from_ascii(b'`'),
        state: ElementState::Pressed,
        repeat: false,
        text: Some("ˋ"),
        modifiers: ctrl,
        right_alt: false,
        is_synthetic: false,
    }
    .dispatch(|event| tree.dispatch(root, event, Default::default()));
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(7),
            ..
        }]
    ));
    assert_eq!(tree.text_edit(root).unwrap().draft(), "typed");
}

#[test]
fn native_context_menu_and_shift_f10_open_at_the_visible_focused_edge() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let target = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    for (id, bounds) in [
        (root, Rect::new(0.0, 0.0, 100.0, 30.0)),
        (target, Rect::new(15.0, 20.0, 30.0, 12.0)),
    ] {
        tree.node_mut(id)
            .and_then(|mut node| node.set_bounds(bounds))
            .unwrap();
    }
    assert!(!tree.set_focus_in(root, target));
    tree.node_mut(target)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    assert!(tree.set_focus_in(root, target));
    tree.set_event_actions(root, &[(EventKind::ContextMenu, ActionId(5))]);
    let mut press = |name, shift, repeat| {
        NativeKey {
            key: &Key::Named(name),
            key_without_modifiers: None,
            physical_key: None,
            right_alt: false,
            state: ElementState::Pressed,
            repeat,
            text: None,
            modifiers: Modifiers {
                shift,
                ..Default::default()
            },
            is_synthetic: false,
        }
        .dispatch(|event| tree.dispatch(root, event, Default::default()));
    };
    press(NamedKey::F10, false, false);
    press(NamedKey::ContextMenu, false, false);
    press(NamedKey::ContextMenu, false, true);
    press(NamedKey::F10, true, false);
    press(NamedKey::F10, true, true);
    let mut actions = tree.drain_actions();
    for _ in 0..2 {
        assert!(matches!(actions.next(), Some(UiAction::Trigger {
            source,
            action: ActionId(5),
            source_kind: ChangeSource::Keyboard,
            point: Some([15.0, 30.0]),
            ..
        }) if source == root));
    }
    assert!(actions.next().is_none());
}
