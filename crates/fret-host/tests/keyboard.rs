#![cfg(not(target_arch = "wasm32"))]

use fret_core::input::{KeyBinding, KeyCode, KeyStroke, Modifiers};
use fret_core::{ActionId, InputEvent, InputResponse, NodeKind, NodeStyle, UiAction, UiTree};
use fret_host::session::NativeKey;
use fret_widgets::primitives::Widgets;
use winit::{
    event::ElementState,
    keyboard::{Key, NamedKey},
};

#[test]
fn native_keys_type_printable_text_after_commands_and_outside_preedit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    let mut widgets = Widgets::default();
    tree.set_text_input(root, true);
    tree.set_focus(Some(root));
    let shortcut = ActionId(1);
    tree.keymap_mut().bind(KeyBinding {
        chord: [KeyStroke {
            key: KeyCode::Character("k".into()),
            modifiers: Modifiers::default(),
        }]
        .into_iter()
        .collect(),
        context: None,
        action: shortcut,
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
    });

    let plain = Modifiers::default();
    let mut route = |tree: &mut UiTree, key: Key, text: &str, modifiers, is_synthetic, state| {
        NativeKey {
            key: &key,
            state,
            repeat: false,
            text: Some(text),
            modifiers,
            is_synthetic,
        }
        .dispatch(|event| widgets.dispatch_input(tree, root, event));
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
    press(&mut tree, Key::Named(NamedKey::Space), " ", plain);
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
    press(
        &mut tree,
        Key::Character("é".into()),
        "é",
        Modifiers { alt: true, ..plain },
    );
    // Winit clears Ctrl+Alt for the AltGr character event.
    press(&mut tree, Key::Character("@".into()), "@", plain);
    let prefix = if cfg!(target_os = "macos") {
        "a7!? é@"
    } else {
        "a7!? @"
    };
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
    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "ni".into(),
            selection_utf16: Some(2..2),
        },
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
    tree.dispatch_input(root, InputEvent::TextCommit("你".into()));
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
