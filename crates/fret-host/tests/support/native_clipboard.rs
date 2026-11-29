use super::{HostedSurface, NativeKey, surface_input};
use fret_core::{
    ActionId, InputEvent, NodeKind, NodeStyle, UiTree,
    input::{KeyBinding, KeyCode, KeyStroke, Modifiers},
};
use winit::{event::ElementState, keyboard::Key};

#[test]
fn native_clipboard_precedes_keymap_and_does_not_commit_during_preedit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("hi".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_text_input(root, true);
    tree.set_focus(Some(root));
    tree.set_text_selection_utf16(root, [0, 2]);
    let command = Modifiers::PRIMARY;
    tree.keymap_mut().bind(KeyBinding {
        chord: [KeyStroke {
            physical_key: None,
            key: KeyCode::Character("v".into()),
            modifiers: command,
        }]
        .into_iter()
        .collect(),
        context: None,
        action: ActionId(1),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
    });
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut buffer = String::new();
    let mut press = |ui: &mut HostedSurface, key: &str, modifiers| {
        NativeKey {
            key_without_modifiers: None,
            physical_key: None,
            right_alt: false,
            key: &Key::Character(key.into()),
            state: ElementState::Pressed,
            repeat: false,
            text: Some(key),
            modifiers,
            is_synthetic: false,
        }
        .dispatch(|event| {
            surface_input(ui, &event, |write| {
                if let Some(text) = write {
                    buffer = text.to_owned();
                }
                Some(buffer.clone())
            })
        });
    };
    press(&mut ui, "x", command);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "");
    press(&mut ui, "v", command);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "hi");
    assert!(ui.tree.drain_actions().next().is_none());
    ui.tree.dispatch_input(
        root,
        InputEvent::ImePreedit {
            text: "ni".into(),
            selection_utf16: Some(2..2),
        },
    );
    press(&mut ui, "v", command);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "hini");
    ui.tree
        .dispatch_input(root, InputEvent::TextCommit("你".into()));
    press(&mut ui, "v", Modifiers::default());
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "hi你v");
}

#[test]
fn action_drain_releases_pointer_lock_without_a_native_input_event() {
    use crate::{
        dock::SurfaceId,
        session::{HostApp, driver::drain_actions},
    };
    use fret_core::{PointerButton, PointerId, input::PointerCapture};
    struct App;
    impl HostApp for App {}

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(tree.capture_pointer(PointerCapture {
        id: PointerId::Mouse,
        target: root,
        button: PointerButton::Primary,
        pointer_lock: true,
        cancel_on_escape: true,
    }));
    assert_eq!(tree.take_pointer_lock_request(), Some(true));
    tree.reset_interactive_state(root);
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut response = Default::default();
    drain_actions(&mut App, SurfaceId(1), &mut ui, None, &mut response);
    assert_eq!(response.pointer_lock, Some(false));
    assert!(ui.tree.take_pointer_lock_request().is_none());
}

#[test]
fn a_shortcut_blocking_layer_prevents_native_clipboard_and_ime_on_background_focus() {
    use fret_core::behaviors::{Layer, LayerKind};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("private".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_text_input(root, true);
    tree.set_focus(Some(root));
    tree.set_text_selection_utf16(root, [0, 7]);
    assert_eq!(tree.copy_selection(root), Some("private"));
    let layer = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer {
            root: layer,
            kind: LayerKind::Popover,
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
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    assert!(ui.tree.ime_query(root).is_none());
    assert!(ui.tree.copy_selection(root).is_none());
    for key in ["c", "x", "v"] {
        let event = InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Character(key.into()),
                modifiers: Modifiers::PRIMARY,
            },
            repeat: false,
        };
        surface_input(&mut ui, &event, |_| {
            panic!("a background editor touched the clipboard")
        });
    }
    surface_input(&mut ui, &InputEvent::TextCommit("X".into()), |_| None);
    assert_eq!(ui.tree.kind(root), Some(&NodeKind::Text("private".into())));
}

#[test]
fn escaped_text_input_passes_copy_cut_and_paste_shortcuts_to_the_keymap() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("hi".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_text_input(root, true);
    tree.set_focus(Some(root));
    tree.dispatch_input(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Escape,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
    );
    assert_eq!(tree.focused(), Some(root));
    assert!(!tree.is_text_editing(root));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    for (index, key) in ["c", "x", "v"].into_iter().enumerate() {
        let action = ActionId(index as u32 + 1);
        let stroke = KeyStroke {
            physical_key: None,
            key: KeyCode::Character(key.into()),
            modifiers: Modifiers::PRIMARY,
        };
        ui.tree.keymap_mut().bind(KeyBinding {
            chord: [stroke.clone()].into_iter().collect(),
            context: None,
            action,
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
        });
        surface_input(
            &mut ui,
            &InputEvent::KeyDown {
                stroke,
                repeat: false,
            },
            |_| panic!("inactive editor accessed clipboard"),
        );
        assert!(
            matches!(ui.tree.drain_actions().next(), Some(fret_core::UiAction::Trigger { action: actual, .. }) if actual == action)
        );
    }
}

#[test]
fn pointer_focused_popover_handles_clipboard_and_ime_above_a_modal() {
    use fret_core::{
        PointerButton, PointerId,
        behaviors::{FocusScope, Layer, LayerKind},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let modal = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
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
    tree.set_focus_scope(
        modal,
        FocusScope {
            trap: true,
            ..Default::default()
        },
    );
    let editor = tree.spawn(
        NodeKind::Text("copy".into()),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    );
    tree.set_bounds(editor, Rect::new(0.0, 0.0, 80.0, 24.0));
    tree.set_text_input(editor, true);
    tree.open_layer(
        root,
        Layer {
            root: editor,
            kind: LayerKind::Popover,
            anchor: Some(modal),
            parent_layer: None,
            placement: None,
            click_through_dismiss: false,
            light_dismiss: false,
            block_shortcuts: false,
            hide_on_close: false,
        },
    )
    .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let down = InputEvent::PointerDown {
        id: PointerId::Mouse,
        x: 5.0,
        y: 5.0,
        button: PointerButton::Primary,
    };
    surface_input(&mut ui, &down, |_| None);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.ime_query(root).is_some());
    assert!(ui.tree.set_text_selection_utf16(editor, [0, 4]));
    let key = |key: &str| InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Character(key.into()),
            modifiers: Modifiers::PRIMARY,
        },
        repeat: false,
    };
    let mut copied = String::new();
    assert!(
        surface_input(&mut ui, &key("c"), |text| {
            copied = text.unwrap().into();
            Some(String::new())
        })
        .consumed
    );
    assert_eq!(copied, "copy");
    assert!(surface_input(&mut ui, &key("v"), |_| Some("paste".into())).consumed);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "paste");
    assert!(
        surface_input(
            &mut ui,
            &InputEvent::ImePreedit {
                text: "ni".into(),
                selection_utf16: Some(2..2)
            },
            |_| None
        )
        .consumed
    );
    assert_eq!(ui.tree.marked_range_utf16(editor), Some(5..7));
    assert!(surface_input(&mut ui, &InputEvent::TextCommit("你".into()), |_| None).consumed);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "paste你");
}

#[test]
fn primary_clipboard_and_select_all_accept_physical_keys_without_accepting_the_other_modifier() {
    use fret_core::PhysicalKey;
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Text("sample".into()), NodeStyle::default());
    tree.set_text_input(root, true);
    tree.set_focus(Some(root));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let key = |letter, modifiers| InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Character("ф".into()),
            modifiers,
            physical_key: PhysicalKey::from_ascii(letter),
        },
        repeat: false,
    };
    let primary = Modifiers::PRIMARY;
    let other = Modifiers {
        ctrl: !primary.ctrl,
        meta: !primary.meta,
        ..Default::default()
    };
    surface_input(&mut ui, &key(b'a', other), |_| {
        panic!("clipboard touched by select all")
    });
    assert_eq!(ui.tree.selected_range_utf16(root), Some(6..6));
    surface_input(&mut ui, &key(b'a', primary), |_| {
        panic!("clipboard touched by select all")
    });
    assert_eq!(ui.tree.selected_range_utf16(root), Some(0..6));
    for letter in *b"cv" {
        surface_input(&mut ui, &key(letter, other), |_| {
            panic!("clipboard touched by the other modifier")
        });
    }
    let mut read = false;
    surface_input(&mut ui, &key(b'c', primary), |value| {
        assert_eq!(value, Some("sample"));
        read = true;
        Some(String::new())
    });
    assert!(read);
    surface_input(&mut ui, &key(b'v', primary), |value| {
        assert_eq!(value, None);
        Some("changed".into())
    });
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "changed");
}
