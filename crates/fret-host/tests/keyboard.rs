#![cfg(not(target_arch = "wasm32"))]

use fret_core::input::{KeyBinding, KeyCode, KeyStroke, Modifiers};
use fret_core::{ActionId, InputEvent, NodeKind, NodeStyle, UiAction, UiTree};
use fret_host::session::NativeKey;
use fret_widgets::primitives::Widgets;
use winit::{event::ElementState, keyboard::Key};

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

    let mut type_key = |tree: &mut UiTree, text: &str, modifiers, alt_graph, state| {
        NativeKey {
            key: &Key::Character(text.into()),
            state,
            repeat: false,
            text: Some(text),
            modifiers,
            alt_graph,
        }
        .dispatch(|event| widgets.dispatch_input(tree, root, event));
    };
    let plain = Modifiers::default();
    let pressed = ElementState::Pressed;
    for text in ["a", "7", "!", "\u{7f}?"] {
        type_key(&mut tree, text, plain, false, pressed);
    }
    type_key(&mut tree, "k", plain, false, pressed);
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
        type_key(&mut tree, "x", modifiers, false, pressed);
    }
    type_key(&mut tree, "\n\t\0", plain, false, pressed);
    type_key(&mut tree, "x", plain, false, ElementState::Released);
    let alt = Modifiers { alt: true, ..plain };
    type_key(&mut tree, "é", alt, false, pressed);
    type_key(
        &mut tree,
        "@",
        Modifiers { ctrl: true, ..alt },
        true,
        pressed,
    );
    assert_eq!(tree.text_edit(root).unwrap().draft(), "a7!?é@");

    tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "ni".into(),
            selection_utf16: Some(2..2),
        },
    );
    type_key(&mut tree, "i", plain, false, pressed);
    assert_eq!(tree.text_edit(root).unwrap().draft(), "a7!?é@ni");
    tree.dispatch_input(root, InputEvent::TextCommit("你".into()));
    tree.set_focus(None);
    type_key(&mut tree, "x", plain, false, pressed);
    assert_eq!(tree.text_edit(root).unwrap().draft(), "a7!?é@你");
}
