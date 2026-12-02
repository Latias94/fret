use fret_core::behaviors::{Layer, LayerKind};
use fret_core::{
    ActionId, ChangeSource, CommandDescriptor, ContextTag, EventKind, InputEvent, KeyBinding,
    KeyChord, KeyCode, KeyStroke, Modifiers, NodeId, NodeKind, NodeStyle, PointerButton, PointerId,
    SeatId, ShortcutPlatform, ShortcutStroke, UiAction, UiTree, UiValue,
};
use fret_render::Rect;

const RENAME: ActionId = ActionId(1);

fn node(tree: &mut UiTree, parent: Option<NodeId>, bounds: Rect) -> NodeId {
    let node = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
    if let Some(parent) = parent {
        tree.append_child(parent, node).unwrap();
    }
    node
}

fn function(tree: &mut UiTree, surface: NodeId, code: u8) -> bool {
    tree.dispatch(
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Function(code), Modifiers::default()),
            repeat: false,
        },
        Default::default(),
    )
    .consumed
}

fn setup() -> (UiTree, NodeId, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let surface = node(&mut tree, None, Rect::new(0.0, 0.0, 180.0, 160.0));
    let outliner = node(&mut tree, Some(surface), Rect::new(0.0, 0.0, 160.0, 65.0));
    let console = node(&mut tree, Some(surface), Rect::new(0.0, 80.0, 160.0, 65.0));
    tree.set_key_context(outliner, Some(ContextTag("Outliner".into())));
    tree.set_key_context(console, Some(ContextTag("LogConsole".into())));
    tree.set_focus(Some(outliner));
    tree.set_command_entity(outliner, Some(UiValue::I64(73)));
    let mut rename = CommandDescriptor::new(RENAME, "Rename").with_enablement(|_, ctx, args| {
        ctx.tags().iter().any(|tag| tag.0 == "Outliner")
            && ctx.entity() == Some(&UiValue::I64(73))
            && matches!(
                args.and_then(UiValue::as_str),
                Some("entity-name" | "shortcut-name")
            )
    });
    rename.default_args = Some("entity-name".into());
    tree.commands_mut().register(rename);
    (tree, surface, outliner, console)
}

#[test]
fn palette_and_shortcuts_use_the_same_remap_and_opening_context() {
    let (mut tree, surface, outliner, console) = setup();
    let surface_origin = tree.surface_origin(surface);
    let original = tree
        .capture_command_context(surface, SeatId::PRIMARY, None)
        .unwrap();
    let mut binding = KeyBinding::new(
        KeyChord::single(KeyStroke::logical(
            KeyCode::Function(2),
            Modifiers::default(),
        )),
        RENAME,
    );
    binding.context = Some(ContextTag("Outliner".into()));
    binding.args = Some("shortcut-name".into());
    assert!(tree.install_keymap(surface, vec![binding]));
    let label = |tree: &UiTree| {
        tree.effective_command_shortcut(RENAME, &original)
            .unwrap()
            .label(tree.shortcut_platform())
    };
    assert_eq!(label(&tree), "F2");
    assert!(tree.commands_mut().remap(
        RENAME,
        Some(KeyChord::single(KeyStroke::logical(
            KeyCode::Function(4),
            Modifiers::default(),
        )))
    ));
    assert_eq!(label(&tree), "F4");
    assert!(!function(&mut tree, surface, 2));
    assert!(function(&mut tree, surface, 4));
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger {
        source, action: RENAME, payload: Some(payload), seat: SeatId::PRIMARY,
        surface: actual_surface, source_kind: ChangeSource::Keyboard, command_context: Some(context), ..
        }) if source == outliner && actual_surface == surface_origin && payload.as_str() == Some("shortcut-name") && *context == original)
    );

    tree.set_focus(Some(console));
    let log = tree
        .capture_command_context(surface, SeatId::PRIMARY, None)
        .unwrap();
    assert!(!tree.command_enabled(RENAME, &log, None));
    assert!(!function(&mut tree, surface, 4));

    let palette = node(&mut tree, None, Rect::new(10.0, 10.0, 110.0, 120.0));
    let query = node(&mut tree, Some(palette), Rect::new(12.0, 12.0, 100.0, 25.0));
    tree.open_layer(
        surface,
        Layer::new(palette, LayerKind::Modal).with(|layer| layer.initial_focus = Some(query)),
    )
    .unwrap();
    assert_eq!(tree.focused(), Some(query));
    assert_eq!(label(&tree), "F4");
    assert!(!tree.execute_overlay_command(
        palette,
        RENAME,
        &original,
        Some("wrong-argument".into()),
        ChangeSource::Keyboard
    ));
    assert!(tree.layers().contains(palette));
    assert!(tree.command_enabled(RENAME, &original, None));
    assert!(tree.execute_overlay_command(palette, RENAME, &original, None, ChangeSource::Keyboard));
    assert_eq!(tree.focused(), Some(outliner));
    assert!(!tree.layers().contains(palette));
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger {
        source, action: RENAME, payload: Some(payload), surface: actual_surface,
        command_context: Some(context), ..
    }) if source == outliner && actual_surface == surface_origin && payload.as_str() == Some("entity-name") && *context == original)
    );
    assert!(tree.commands_mut().remap(RENAME, None));
    assert_eq!(label(&tree), "F2");
}

#[test]
fn removing_a_registered_command_revokes_its_host_bindings() {
    for register_first in [false, true] {
        let (mut tree, surface, _, _) = setup();
        tree.commands_mut().remove(RENAME);
        let register = |tree: &mut UiTree| {
            tree.commands_mut()
                .register(CommandDescriptor::new(RENAME, "Rename").with_enablement(
                    |_, _, args| args.and_then(UiValue::as_str) == Some("shortcut-name"),
                ));
        };
        if register_first {
            register(&mut tree);
        }
        let mut binding = KeyBinding::new(
            KeyChord::single(KeyStroke::logical(
                KeyCode::Function(4),
                Modifiers::default(),
            )),
            RENAME,
        );
        binding.args = Some("shortcut-name".into());
        tree.keymap_mut().bind(binding);
        if !register_first {
            register(&mut tree);
        }
        assert!(function(&mut tree, surface, 4));
        assert!(
            matches!(tree.drain_actions().next(), Some(UiAction::Trigger {
            action: RENAME, payload: Some(args), command_context: Some(_), ..
        }) if args.as_str() == Some("shortcut-name"))
        );

        assert!(tree.commands_mut().remove(RENAME).is_some());
        assert!(!function(&mut tree, surface, 4));
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn queued_actions_distinguish_identical_roots_in_different_trees() {
    let issue_action = || {
        let (mut tree, surface, outliner, _) = setup();
        let context = tree
            .capture_command_context(surface, SeatId::PRIMARY, Some(outliner))
            .unwrap();
        assert!(tree.execute_command(RENAME, &context, None, ChangeSource::Programmatic));
        let origin = tree.pending_actions()[0].surface();
        assert_eq!(origin, context.surface_origin());
        assert_eq!(origin, tree.surface_origin(surface));
        origin
    };
    let first = issue_action();
    let second = issue_action();
    assert_eq!(first.root, second.root);
    assert_ne!(first, second);
}

#[test]
fn right_click_context_captures_the_hit_entity_and_focus_separately() {
    let (mut tree, surface, outliner, console) = setup();
    let label = node(&mut tree, Some(outliner), Rect::new(8.0, 10.0, 80.0, 24.0));
    tree.set_event_actions(outliner, &[(EventKind::ContextMenu, ActionId(10))]);
    tree.set_focus(Some(console));
    let point = [15.0, 15.0];
    assert!(
        tree.dispatch(
            surface,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Secondary,
                point,
            },
            Default::default()
        )
        .consumed
    );
    let Some(UiAction::Trigger {
        source,
        action: ActionId(10),
        point: Some(opening_point),
        command_context: Some(context),
        ..
    }) = tree.drain_actions().next()
    else {
        panic!("expected a context menu request")
    };
    assert_eq!(source, outliner);
    assert_eq!(opening_point, point);
    assert_eq!(context.focus(), Some(console));
    assert_eq!(context.target(), label);
    assert_eq!(context.entity(), Some(&UiValue::I64(73)));
    assert_eq!(context.tags(), &[ContextTag("Outliner".into())]);
    let menu = node(&mut tree, None, Rect::new(15.0, 15.0, 50.0, 70.0));
    tree.open_layer(surface, Layer::new(menu, LayerKind::Menu))
        .unwrap();
    assert!(tree.execute_overlay_command(menu, RENAME, &context, None, ChangeSource::Mouse));
    assert_eq!(tree.focused(), Some(console));
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger {
        source, action: RENAME, source_kind: ChangeSource::Mouse, command_context: Some(actual), ..
    }) if source == label && actual == context)
    );

    tree.open_layer(surface, Layer::new(menu, LayerKind::Menu))
        .unwrap();
    tree.rotate_semantic_ids(outliner);
    assert!(!tree.command_enabled(RENAME, &context, None));
    assert!(!tree.execute_overlay_command(menu, RENAME, &context, None, ChangeSource::Mouse));
    assert!(tree.layers().contains(menu));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn authored_context_menu_preserves_its_opening_snapshot_until_delivery() {
    let (mut tree, surface, outliner, console) = setup();
    let owner = std::sync::Arc::new(());
    tree.set_authored_event_handlers(
        outliner,
        &[(EventKind::ContextMenu, 8)],
        std::sync::Arc::downgrade(&owner),
    );
    assert!(tree.trigger_context_menu(outliner, ChangeSource::Mouse, Some([10.0, 10.0])));
    tree.set_focus(Some(console));
    let [(offset, event)] = tree.take_authored_events().try_into().unwrap();
    assert_eq!(offset, 0);
    assert_eq!(event.handler, 8);
    let context = event.command_context.unwrap();
    assert_eq!(context.focus(), Some(outliner));
    assert_eq!(context.surface(), surface);
    assert_eq!(context.target(), outliner);
    assert_eq!(context.entity(), Some(&UiValue::I64(73)));
}

#[test]
fn runtime_primary_labels_match_the_effective_event_and_conflicts() {
    let (mut tree, surface, _, _) = setup();
    let original = tree
        .capture_command_context(surface, SeatId::PRIMARY, None)
        .unwrap();
    let key = KeyCode::Character("k".into());
    let chord = KeyChord::single(ShortcutStroke {
        stroke: KeyStroke::logical(key.clone(), Modifiers::default()),
        primary: true,
    });
    let other = ActionId(11);
    tree.commands_mut()
        .register(CommandDescriptor::new(other, "Other"));
    let binding = KeyBinding::new(chord.clone(), RENAME);
    assert!(tree.install_keymap(surface, vec![binding.clone()]));
    let send = |tree: &mut UiTree, platform: ShortcutPlatform| {
        tree.dispatch(
            surface,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key.clone(), platform.primary_modifiers()),
                repeat: false,
            },
            Default::default(),
        )
    };
    for (platform, wrong, label) in [
        (ShortcutPlatform::MacOs, ShortcutPlatform::Control, "⌘K"),
        (ShortcutPlatform::Control, ShortcutPlatform::MacOs, "Ctrl+K"),
    ] {
        tree.set_shortcut_platform(platform);
        assert_eq!(
            tree.effective_command_shortcut(RENAME, &original)
                .unwrap()
                .label(platform),
            label
        );
        assert!(!send(&mut tree, wrong).consumed);
        assert!(send(&mut tree, platform).consumed);
        assert!(matches!(
            tree.drain_actions().next(),
            Some(UiAction::Trigger { action: RENAME, .. })
        ));
    }
    let mut higher = KeyBinding::new(chord, other);
    higher.layer = 1;
    assert!(tree.install_keymap(surface, vec![binding, higher]));
    assert!(tree.effective_command_shortcut(RENAME, &original).is_none());
    assert!(send(&mut tree, ShortcutPlatform::Control).consumed);
    assert!(
        matches!(tree.drain_actions().next(), Some(UiAction::Trigger { action, .. }) if action == other)
    );
}
