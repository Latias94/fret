use fret_core::{
    ActionId, CommandDescriptor, ContextTag, InputEvent, KeyBinding, KeyChord, KeyCode, KeyStroke,
    Modifiers, SeatId, UiTree,
};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};

#[test]
fn dropping_the_blueprint_handle_retires_shortcuts_before_tree_cleanup() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for (command, label) in [
        ("editor.rename", "Rename"),
        ("editor.rename_many", "Rename many"),
    ] {
        let id = store.action_interner_mut().intern(command);
        tree.commands_mut()
            .register(CommandDescriptor::new(id, label));
    }
    let unregistered = store.action_interner_mut().intern("editor.unregistered");
    let source = r#"
        action editor.rename
        action editor.rename_many
        action editor.unregistered
        key-context Outliner {
            bind "F2" editor.rename
            bind "F2 F3 F4" editor.rename_many
            bind "F6" editor.unregistered args=demo
        }
        template Main {
            box id=outliner key-context=Outliner focusable=#true
        }
    "#;
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let row = tree.children(root)[0];
    assert!(tree.set_focus_in(root, row));
    let command = ActionId(42);
    tree.commands_mut().register(
        CommandDescriptor::new(command, "Host command")
            .with_enablement(|_, context, _| context.tags().iter().any(|tag| tag.0 == "Outliner")),
    );
    let mut scoped = KeyBinding::new(
        KeyChord::single(KeyStroke::logical(
            KeyCode::Function(5),
            Modifiers::default(),
        )),
        command,
    );
    scoped.context = Some(ContextTag("Outliner".into()));
    tree.keymap_mut().bind(scoped);
    let opening = tree
        .capture_command_context(root, SeatId::PRIMARY, None)
        .unwrap();
    assert!(tree.command_enabled(command, &opening, None));
    assert!(tree.effective_command_shortcut(command, &opening).is_some());
    let press = |tree: &mut UiTree, function| {
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Function(function), Modifiers::default()),
                repeat: false,
            },
            Default::default(),
        )
        .consumed
    };
    assert!(!press(&mut tree, 6));
    tree.commands_mut()
        .register(CommandDescriptor::new(unregistered, "Temporary"));
    assert!(press(&mut tree, 6));
    assert!(
        matches!(tree.drain_actions().next(), Some(fret_core::UiAction::Trigger {
        action, payload: Some(arg), command_context: Some(_), ..
    }) if action == unregistered && arg.as_str() == Some("demo"))
    );
    assert!(tree.commands_mut().remove(unregistered).is_some());
    assert!(!press(&mut tree, 6));
    assert!(press(&mut tree, 2));
    assert!(tree.pending_key_chord().is_some());

    drop(mount);
    assert_eq!(tree.children(root), &[row]);
    assert_eq!(tree.focused(), Some(row));
    assert!(
        tree.capture_command_context(root, SeatId::PRIMARY, None)
            .unwrap()
            .tags()
            .is_empty()
    );
    assert!(tree.effective_command_shortcut(command, &opening).is_none());
    assert!(!tree.command_enabled(command, &opening, None));
    assert!(tree.pending_key_chord().is_none());
    assert!(!tree.tick_animations(1.0));
    for function in [2, 3, 4, 5] {
        assert!(!press(&mut tree, function));
    }
    assert!(tree.pending_actions().is_empty());
}
