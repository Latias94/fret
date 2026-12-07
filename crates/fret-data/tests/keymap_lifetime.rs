use fret_core::{
    ActionId, CommandDescriptor, CommandRoute, ContextFallback, ContextLookup, ContextTag,
    InputEvent, KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers, PointerButton, PointerId,
    SeatId, UiAction, UiTree, UiValue,
};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::Rect;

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
        @fret(1)

        action editor_rename() = "editor.rename"
        action editor_rename_many() = "editor.rename_many"
        action editor_unregistered() = "editor.unregistered"
        keymap Outliner {
            @shortcut("F2", editor_rename)
            @shortcut("F2 F3 F4", editor_rename_many)
            @shortcut("F6", editor_unregistered)
        }
        template Main {
            box &outliner {
                key-context: "Outliner"
                focusable: true
            }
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
        action, payload: None, command_context: Some(_), ..
    }) if action == unregistered)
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

#[test]
fn authored_slots_bind_hot_reload_and_retire_with_their_mount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("current_target");
    assert!(store.set(path, UiValue::I64(7)));
    let action = store.action_interner_mut().intern("inspect");
    tree.commands_mut()
        .register(CommandDescriptor::new(action, "Inspect"));
    let source = r#"
        @fret(1)

        action inspect() = "inspect"
        keymap {
            @shortcut("F2", inspect, route: "hover-then-focus")
        }
        template Main {
            box &hovered {
                key-context: "Pane"
                command-context {
                    mask document
                    target: current_target
                }
            }
            box &focused {
                key-context: "Pane"
                focusable: true
                command-context { target: 99 }
            }
        }
    "#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [hovered, focused] = <[fret_core::NodeId; 2]>::try_from(tree.children(root)).unwrap();
    for (node, bounds) in [
        (root, Rect::new(0.0, 0.0, 100.0, 100.0)),
        (hovered, Rect::new(0.0, 0.0, 100.0, 40.0)),
        (focused, Rect::new(0.0, 50.0, 100.0, 40.0)),
    ] {
        tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    }
    assert!(tree.set_focus_in(root, focused));
    tree.push_context_fallback(ContextFallback::new([("document", "workspace".into())]));
    let _ = tree.dispatch(
        root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [15.0, 20.0],
            delta: [15.0, 20.0],
        },
        Default::default(),
    );
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Function(2), Modifiers::default()),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
    let [
        UiAction::Trigger {
            command_context: Some(opening),
            ..
        },
    ] = tree.pending_actions()
    else {
        panic!("expected the hovered route's command");
    };
    let opening = opening.clone();
    assert_eq!(tree.focused(), Some(focused));
    assert_eq!(
        (opening.route(), opening.target()),
        (CommandRoute::Hover, hovered)
    );
    assert_eq!(opening.slot("document"), ContextLookup::Masked);
    assert_eq!(
        opening.slot_typed("target", UiValue::as_i64),
        ContextLookup::Found(7)
    );

    let capture = |tree: &UiTree| {
        tree.capture_command_context(root, SeatId::PRIMARY, Some(hovered))
            .unwrap()
    };
    assert!(store.set(path, UiValue::I64(19)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!opening.is_valid_in(&tree));
    assert_eq!(
        capture(&tree).slot_typed("target", UiValue::as_i64),
        ContextLookup::Found(19)
    );

    let updated = source.replace("mask document", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&updated).unwrap(),
    )
    .unwrap();
    assert_eq!(
        capture(&tree).slot_typed("document", UiValue::as_str),
        ContextLookup::Found("workspace")
    );
    let current = capture(&tree);
    assert!(current.is_valid_in(&tree));
    drop(mount);
    assert!(tree.kind(hovered).is_some());
    assert!(!current.is_valid_in(&tree));
    assert_eq!(capture(&tree).slot("target"), ContextLookup::Missing);
}

#[test]
fn authored_context_menu_inherits_the_hit_row_over_the_event_anchor() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let open = store.path("menu_open");
    assert!(store.set(open, UiValue::Bool(false)));
    let source = r#"
        @fret(1)

        action show()
        template Main {
            box &pane {
                command-context { document: "doc-a" }
                on context-menu => emit show()
                box &row {
                    command-context { target: 42 }
                }
            }
            box &menu @anchor-to(&pane) {
                layer: "menu"
                open: menu_open
                placement: "context-menu"
                box &item {
                    command-context { field: "color" }
                    focusable: true
                }
            }
        }
    "#;
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [pane, menu] = <[fret_core::NodeId; 2]>::try_from(tree.children(root)).unwrap();
    let row = tree.children(pane)[0];
    for node in [root, pane, row] {
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0))
            .unwrap();
    }
    assert!(
        tree.dispatch(
            root,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Secondary,
                point: [20.0, 20.0],
            },
            Default::default()
        )
        .consumed
    );
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(actions.iter().any(|action| matches!(action,
        UiAction::Trigger { source, action, command_context: Some(context), .. }
        if *source == pane && context.target() == row
            && store.action_interner().resolve(*action) == Some("show")
    )));
    assert!(store.set(open, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.layers().contains(menu));
    let item = tree.children(menu)[0];
    let context = tree
        .capture_command_context(root, SeatId::PRIMARY, Some(item))
        .unwrap();
    assert_eq!(context.opener().unwrap().target(), row);
    assert_eq!(
        context.slot_typed("document", UiValue::as_str),
        ContextLookup::Found("doc-a")
    );
    assert_eq!(
        context.slot_typed("target", UiValue::as_i64),
        ContextLookup::Found(42)
    );
    assert_eq!(
        context.slot_typed("field", UiValue::as_str),
        ContextLookup::Found("color")
    );
    assert!(context.is_valid_in(&tree));
    tree.retire_occupant(row).unwrap();
    assert!(!context.is_valid_in(&tree));
}
