use super::{HostedSurface, NativeKey, ime_input, surface_input};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, InputEvent, NodeKind, NodeStyle, UiTree, Utf16Range,
    input::{KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers},
};
use winit::{
    event::{ElementState, Ime},
    keyboard::Key,
};

#[test]
fn native_clipboard_precedes_keymap_and_does_not_commit_during_preedit() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("hi".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let _ = tree.set_text_selection_utf16(root, [0, 2]);
    let command = Modifiers::PRIMARY;
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke {
            physical_key: None,
            key: KeyCode::Character("v".into()),
            modifiers: command,
        }),
        context: None,
        action: ActionId(1),
        layer: 0,
        allow_in_text_input: true,
        repeat: false,
        route: Default::default(),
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
    let _ = ui.tree.dispatch(
        root,
        InputEvent::ImePreedit {
            text: "ni".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(2, 2)),
        },
        Default::default(),
    );
    press(&mut ui, "v", command);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "hini");
    let _ = ui.tree.dispatch(
        root,
        InputEvent::TextCommit("你".into()),
        Default::default(),
    );
    press(&mut ui, "v", Modifiers::default());
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "hi你v");
}

#[test]
fn primary_selection_paste_commits_field_and_invalidates_validation_in_one_turn() {
    use fret_base::BaseRuntime;
    use fret_core::{ChangeSource, EditMode, EditPhase, UiAction, UiValue};
    use fret_data::{DataStore, parse_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let path = store.path("title");
    assert!(store.set(path, UiValue::from("Draft")));
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
            @fret(1)
            template Surface {
                field &title {
                    key: "title"
                    value <=> title using enter
                    text_input &editor @part(input) {
                        key: "editor"
                        width: 160px
                        height: 28px
                        middle-mouse-paste: true
                    }
                }
            }
        "#,
            )
            .unwrap(),
            "Surface",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let field_root = tree.find_by_key(root, "title").unwrap();
    let field = controls.control(field_root).unwrap();
    let editor = tree.find_by_key(root, "editor").unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    ui.layout(
        crate::session::SurfaceCoordinates::new([200, 60], 1.0, 1.0).surface(),
        &mut text,
    );
    assert!(ui.tree.set_focus_in(root, editor));
    assert!(ui.tree.set_text_selection_utf16(editor, [5, 5]));
    let validation = ui
        .controls
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    let caret = ui
        .tree
        .bounds_for_range_utf16(editor, Utf16Range::new(5, 5), &mut text)
        .unwrap();
    let response = surface_input(
        &mut ui,
        &InputEvent::PointerDown {
            id: fret_core::PointerId::Mouse,
            button: fret_core::PointerButton::Middle,
            point: [caret.x, caret.y + caret.height / 2.0],
        },
        |_| None,
    );
    assert_eq!(response.primary_paste, Some(editor));
    ui.apply_primary_paste(response.primary_paste.unwrap(), " title");

    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Draft title");
    assert_eq!(ui.tree.state_attr(field_root, "data-dirty"), Some("true"));
    assert!(
        !ui.controls
            .resolve_field_validation(&mut ui.tree, validation, Ok(()))
    );
    assert!(ui.tree.drain_actions().any(|action| {
        matches!(action, UiAction::SetPath {
            path: target,
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Mouse,
            mode: EditMode::Absolute(value),
            ..
        } if target == path && value.as_str() == Some("Draft title"))
    }));
}

#[test]
fn native_clipboard_updates_a_typing_drag_numbers_live_edit_and_validation() {
    use fret_base::{BaseRuntime, PartId, WriteIssue};
    use fret_core::{
        ChangeSource, EditMode, EditPhase, PseudoState, UiAction, UiValue,
        layout::{LayoutPass, ViewportMetrics},
    };
    use fret_data::{DataStore, parse_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let path = store.path("amount");
    assert!(store.set(path, 10_i64.into()));
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
    @fret(1)

    extern amount: Number = "amount"
    template Surface {
        drag_number &number {
            key: "number"
            value <=> amount
            min: 0
            max: 100
            integer: true
            width: 120px
            height: 30px
            text_input &editor @part(input) {
                key: "editor"
                width: 100px
                height: 30px
            }
            box @part(handle) {
                width: 20px
                height: 30px
            }
        }
    }
    "#,
            )
            .unwrap(),
            "Surface",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let control = controls
        .control(tree.find_by_key(root, "number").unwrap())
        .unwrap();
    let id = controls
        .state(control)
        .unwrap()
        .part(PartId("input"))
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 60.0])));
    assert!(tree.set_focus_in(root, id));
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let key = |code, modifiers| InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, modifiers),
        repeat: false,
    };
    let enter = key(KeyCode::Enter, Modifiers::default());
    let paste_key = key(KeyCode::Character("v".into()), Modifiers::PRIMARY);
    let cut = key(KeyCode::Character("x".into()), Modifiers::PRIMARY);
    let paste = |ui: &mut HostedSurface, text: &str| {
        surface_input(ui, &paste_key, |write| {
            assert_eq!(write, None);
            Some(text.into())
        })
        .consumed
    };
    let mut transaction = None;
    let mut edits = |ui: &mut HostedSurface, expected: &[(EditPhase, i64)]| {
        let actions: Vec<_> = ui.tree.drain_actions().collect();
        assert_eq!(actions.len(), expected.len());
        for (action, &(expected_phase, value)) in actions.into_iter().zip(expected) {
            let UiAction::SetPath {
                source,
                path: target,
                mode: EditMode::Absolute(UiValue::I64(actual)),
                phase,
                source_kind: ChangeSource::Keyboard,
                tx,
                channel: None,
                ..
            } = action
            else {
                panic!("{action:?}");
            };
            assert_eq!(
                (source, target, phase, actual),
                (
                    ui.controls.state(control).unwrap().node(),
                    path,
                    expected_phase,
                    value
                )
            );
            assert_eq!(tx, *transaction.get_or_insert(tx));
        }
    };
    let assert_draft = |ui: &HostedSurface, text, value, error: Option<&str>| {
        assert_eq!(ui.tree.focused(), Some(id));
        assert!(ui.tree.is_text_editing(id));
        assert_eq!(ui.tree.text_edit(id).unwrap().draft(), text);
        let state = ui.controls.state(control).unwrap();
        assert_eq!(
            state.displayed_value().as_i64().map(|n| n as f64),
            Some(value)
        );
        let issue = state.issue().and_then(|issue| match issue {
            WriteIssue::Rejected(rejection) => Some(rejection.code.as_str()),
            _ => None,
        });
        assert_eq!(issue, error);
        assert_eq!(
            ui.tree.pseudo_state(id).contains(PseudoState::INVALID),
            error.is_some()
        );
    };

    ui.tree.set_text_editing(id, true);
    assert_draft(&ui, "10", 10.0, None);
    assert!(ui.tree.set_text_selection_utf16(id, [0, 2]));
    assert!(paste(&mut ui, "42"));
    edits(&mut ui, &[(EditPhase::Begin, 10)]);
    assert_draft(&ui, "42", 42.0, None);

    assert!(ui.tree.set_text_selection_utf16(id, [0, 2]));
    assert!(paste(&mut ui, "43x"));
    assert!(ui.tree.drain_actions().next().is_none());
    assert_draft(&ui, "43x", 42.0, Some("invalid-number"));

    assert!(ui.tree.set_text_selection_utf16(id, [2, 3]));
    assert!(
        surface_input(&mut ui, &cut, |write| {
            assert_eq!(write, Some("x"));
            Some(String::new())
        })
        .consumed
    );
    edits(&mut ui, &[]);
    assert_draft(&ui, "43", 43.0, None);

    assert!(surface_input(&mut ui, &enter, |_| None).consumed);
    assert!(!ui.tree.is_text_editing(id));
    edits(&mut ui, &[(EditPhase::Commit, 43)]);
}

#[test]
fn unfocused_native_clipboard_leaves_the_preserved_editor_untouched() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("typed".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    assert!(tree.set_text_selection_utf16(root, [1, 4]));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert!(!ui.tree.window_has_focus(root));
    assert_eq!(ui.tree.focused(), Some(root));
    assert!(ui.tree.is_text_editing(root));

    let press = |letter: &str| InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Character(letter.into()), Modifiers::PRIMARY),
        repeat: false,
    };
    for letter in ["c", "x", "v"] {
        let response = surface_input(&mut ui, &press(letter), |_| {
            panic!("unfocused editor accessed the native clipboard for {letter}")
        });
        assert!(!response.consumed);
    }
    assert_eq!(
        ui.tree.selected_range_utf16(root),
        Some(Utf16Range::new(1, 4))
    );
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "typed");

    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    let pasted = surface_input(&mut ui, &press("v"), |write| {
        assert_eq!(write, None);
        Some("X".into())
    });
    assert!(pasted.consumed);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "tXd");
}

#[test]
fn native_ime_disable_after_blur_preserves_selection_and_allows_a_new_composition() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("value".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    assert!(tree.set_text_selection_utf16(root, [1, 3]));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let preedit = ime_input(Ime::Preedit("候🐱".into(), Some((7, 7)))).unwrap();
    assert!(surface_input(&mut ui, &preedit, |_| None).consumed);
    assert_eq!(
        ui.tree.marked_range_utf16(root),
        Some(Utf16Range::new(1, 4))
    );
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "v候🐱ue");

    surface_input(&mut ui, &InputEvent::WindowFocus(false), |_| None);
    assert_eq!(ui.tree.marked_range_utf16(root), None);
    assert!(ime_input(Ime::Disabled).is_none());
    assert!(!surface_input(&mut ui, &preedit, |_| None).consumed);
    assert_eq!(
        ui.tree.selected_range_utf16(root),
        Some(Utf16Range::new(1, 3))
    );
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "value");

    surface_input(&mut ui, &InputEvent::WindowFocus(true), |_| None);
    assert!(surface_input(&mut ui, &preedit, |_| None).consumed);
    let commit = ime_input(Ime::Commit("你".into())).unwrap();
    assert!(surface_input(&mut ui, &commit, |_| None).consumed);
    assert_eq!(ui.tree.marked_range_utf16(root), None);
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "v你ue");
}

#[test]
fn action_drain_releases_pointer_lock_without_a_native_input_event() {
    use crate::{
        SurfaceId,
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
    let mut text = TextLayoutCache::new();
    let mut response = Default::default();
    drain_actions(
        &mut App,
        &mut Default::default(),
        (crate::HostWindowId::PRIMARY, SurfaceId(1)),
        &mut ui,
        None,
        &mut response,
        &mut text,
    );
    assert_eq!(response.pointer_lock, Some(false));
    assert!(ui.tree.take_pointer_lock_request().is_none());
}

#[test]
fn a_shortcut_blocking_layer_prevents_native_clipboard_and_ime_on_background_focus() {
    use fret_core::behaviors::{Layer, LayerKind};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("private".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let _ = tree.set_text_selection_utf16(root, [0, 7]);
    assert_eq!(tree.copy_selection(root), Some("private"));
    let layer = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(layer, LayerKind::Popover).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(ui.tree.ime_query(root, &mut text).is_none());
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
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(root, Some(Default::default()));
    tree.set_focus(Some(root));
    let _ = tree.dispatch(
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key: KeyCode::Escape,
                modifiers: Modifiers::default(),
            },
            repeat: false,
        },
        Default::default(),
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
            when: None,
            args: None,
            chord: KeyChord::single(stroke.clone()),
            context: None,
            action,
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
            route: Default::default(),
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
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.open_layer(
        root,
        Layer::new(modal, LayerKind::Modal).with(|layer| {
            layer.block_shortcuts = true;
        }),
    )
    .unwrap();
    tree.set_focus_scope(
        modal,
        Some(FocusScope {
            trap: true,
            ..Default::default()
        }),
    );
    let editor = tree.spawn(
        NodeKind::Text("copy".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.node_mut(editor)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 24.0)))
        .unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    tree.open_layer(
        root,
        Layer::new(editor, LayerKind::Popover).with(|layer| {
            layer.anchor = Some(modal);
        }),
    )
    .unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let down = InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [5.0, 5.0],
    };
    surface_input(&mut ui, &down, |_| None);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.ime_query(root, &mut text).is_some());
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
                selection_utf16: Some(fret_core::Utf16Range::new(2, 2))
            },
            |_| None
        )
        .consumed
    );
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(fret_core::Utf16Range::new(5, 7))
    );
    assert!(surface_input(&mut ui, &InputEvent::TextCommit("你".into()), |_| None).consumed);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "paste你");
}

#[test]
fn primary_clipboard_and_select_all_accept_physical_keys_without_accepting_the_other_modifier() {
    use fret_core::PhysicalKey;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("sample".into()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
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
    assert_eq!(
        ui.tree.selected_range_utf16(root),
        Some(fret_core::Utf16Range::new(6, 6))
    );
    surface_input(&mut ui, &key(b'a', primary), |_| {
        panic!("clipboard touched by select all")
    });
    assert_eq!(
        ui.tree.selected_range_utf16(root),
        Some(fret_core::Utf16Range::new(0, 6))
    );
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
