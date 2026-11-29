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
    let command = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    tree.keymap_mut().bind(KeyBinding {
        chord: [KeyStroke {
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
    use super::{HostApp, SurfaceId, drain_actions};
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
