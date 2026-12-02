use fret_core::{
    ChangeSource, CursorIcon, EditMode, EditPhase, InputEvent, InputResponse, NavDirection, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, UiAction, UiTree, UiValue,
    input::{GestureSlop, KeyCode, KeyStroke, Modifiers, PointerCapture, PointerPhase},
    layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsNumeric, SemanticsRole},
};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_widgets::{
    DragNumber, NumberFeedback, NumberFormat, Primitive, WIDGET_TAGS, Widgets,
    primitives::NumberRange,
};

const PATH: PathId = PathId(7);

struct NumberUi {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
    id: NodeId,
    path: PathId,
}

impl NumberUi {
    fn new(value: UiValue, range: NumberRange, speed: f32) -> Self {
        Self::with_format(value, range, speed, NumberFormat::default())
    }

    fn with_format(value: UiValue, range: NumberRange, speed: f32, format: NumberFormat) -> Self {
        let mut tree = UiTree::new();
        let mut widgets = Widgets::default();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(200.0);
                style.height = Length::Px(80.0);
                style.flex_direction = FlexDirection::Column;
            }),
        );
        let control_style = NodeStyle::default().with(|style| {
            style.width = Length::Px(160.0);
            style.height = Length::Px(30.0);
        });
        let id = widgets
            .spawn(
                &mut tree,
                Some(root),
                Primitive::DragNumber(DragNumber {
                    value,
                    range,
                    speed,
                    path: Some(PATH),
                    format,
                }),
                control_style.clone(),
            )
            .unwrap();
        widgets
            .spawn(
                &mut tree,
                Some(root),
                Primitive::Button {
                    label: "Next".into(),
                    action: None,
                },
                control_style,
            )
            .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 80.0])));
        assert!(tree.set_focus_in(root, id));
        Self {
            tree,
            widgets,
            root,
            id,
            path: PATH,
        }
    }

    fn authored(
        value: UiValue,
        min: Option<UiValue>,
        max: Option<UiValue>,
    ) -> (Self, DataStore, MountedBlueprint, NodeId) {
        Self::mount_number(value, min, max, false)
    }

    fn mount_number(
        value: UiValue,
        min: Option<UiValue>,
        max: Option<UiValue>,
        bare: bool,
    ) -> (Self, DataStore, MountedBlueprint, NodeId) {
        let mut store = DataStore::new();
        let path = store.path("amount");
        assert!(store.set(path, value));
        for (name, value) in [("minimum", min), ("maximum", max)] {
            if let Some(value) = value {
                let bound = store.path(name);
                assert!(store.set(bound, value));
            }
        }
        let number = if bare {
            r#"drag_number id=input bind:value="{amount}" min="{minimum}" max="{maximum}" step=2 unit=px width=160 height=30"#
        } else {
            r#"
                drag_number bind:value="{amount}" min="{minimum}" max="{maximum}" \
                    step=2 unit=px width=160 height=30 focusable=#false \
                    hide-scrub-cursor="{hide_scrub_cursor}" {
                    box id=fill part=fill position=absolute width=0 height=30 pointer-filter=ignore-tree
                    box id=handle part=handle width=40 height=30
                    text id=input part=input width=120 height=30
                }
            "#
        };
        let source = format!(
            r#"
            template Number {{
                box width=200 height=80 flex-direction=column {{
                    {number}
                    button "Next" width=160 height=30
                }}
            }}
        "#,
        );
        Self::mount_source(&source, store, path)
    }

    fn studio_scrub_number() -> (Self, DataStore, MountedBlueprint, NodeId) {
        let source = concat!(
            include_str!("../../../registries/fret-ui-studio/themes/dark.fret"),
            "\n",
            include_str!("../../../registries/fret-ui-studio/components/scrub_number.fret"),
            "\n",
            r#"
            template Number {
                box width=200 height=80 flex-direction=column {
                    use ScrubNumber target="{amount}" min=0 max="{maximum}" label="{scrub_label}" drag_speed=1
                    button "Next" id=next width=160 height=30
                }
            }
            "#,
        );
        let mut store = DataStore::new();
        for (name, value) in [
            ("amount", 25.0.into()),
            ("maximum", 100.0.into()),
            ("scrub_label", "Drag".into()),
        ] {
            let path = store.path(name);
            assert!(store.set(path, value));
        }
        let path = store.find_path("amount").unwrap();
        Self::mount_source(source, store, path)
    }

    fn mount_source(
        source: &str,
        mut store: DataStore,
        path: PathId,
    ) -> (Self, DataStore, MountedBlueprint, NodeId) {
        let mut tree = UiTree::new();
        let mut widgets = Widgets::default();
        let mount = parse_blueprint(source)
            .unwrap()
            .compile(WIDGET_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Number",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let root = mount.root();
        let id = tree.find_by_key(root, "input").unwrap();
        let handle = tree.find_by_key(root, "handle").unwrap_or(id);
        let delta = mount.take_delta(&mut store);
        widgets.sync_mount(&mut tree, &store, &mount, &delta);
        widgets.sync_store(&mut tree, &store);
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 80.0])));
        assert!(tree.set_focus_in(root, id));
        (
            Self {
                tree,
                widgets,
                root,
                id,
                path,
            },
            store,
            mount,
            handle,
        )
    }

    fn flush_authored(&mut self, store: &mut DataStore, mount: &mut MountedBlueprint) {
        mount.flush(&mut self.tree, store).unwrap();
        let delta = mount.take_delta(store);
        self.widgets
            .sync_mount(&mut self.tree, store, mount, &delta);
        self.widgets.sync_store(&mut self.tree, store);
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([200.0, 80.0])));
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch(&mut self.tree, self.root, event, Default::default())
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.modified_key(key, Modifiers::default())
    }

    fn modified_key(&mut self, key: KeyCode, modifiers: Modifiers) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
    }

    fn modifiers(&mut self, shift: bool, alt: bool) {
        self.tree.set_input_modifiers(Modifiers {
            shift,
            alt,
            ..Modifiers::default()
        });
    }

    fn mouse(&mut self, phase: PointerPhase, x: f32) -> InputResponse {
        self.send(phase.at(PointerId::Mouse, [x, 12.0]))
    }

    fn numeric(&self) -> SemanticsNumeric {
        let semantics = self.tree.semantic_node(self.id).unwrap();
        assert_eq!(semantics.role, SemanticsRole::SpinButton);
        semantics.numeric.unwrap()
    }

    fn assert_label(&self, value: &str) {
        assert_eq!(self.tree.kind(self.id), Some(&NodeKind::Text(value.into())));
    }

    fn actions(&mut self) -> Vec<(EditPhase, EditMode, ChangeSource)> {
        let expected = (self.id, self.path);
        self.tree
            .drain_actions()
            .map(|action| {
                let UiAction::SetPath {
                    source,
                    path,
                    mode,
                    phase,
                    source_kind,
                    ..
                } = action
                else {
                    panic!("expected a numeric edit, got {action:?}");
                };
                assert_eq!((source, path), expected);
                (phase, mode, source_kind)
            })
            .collect()
    }

    fn assert_commit(&mut self, value: UiValue, source: ChangeSource) {
        assert_eq!(
            self.actions(),
            [(EditPhase::Commit, EditMode::Absolute(value), source)]
        );
    }

    fn type_draft(&mut self, text: &str) {
        assert!(self.tree.set_focus_in(self.root, self.id));
        assert!(self.key(KeyCode::Enter).consumed);
        assert!(self.tree.is_text_editing(self.id));
        assert!(self.send(InputEvent::TextCommit(text.into())).consumed);
    }
}

#[test]
fn integer_keys_keep_exact_values_and_use_ten_whole_steps_per_page() {
    use KeyCode::{Arrow, End, Home, PageDown, PageUp};
    use NavDirection::{Down, Up};
    let min = 1_i64 << 53;
    let max = min + 20;
    let mut ui = NumberUi::new(
        UiValue::I64(min + 4),
        NumberRange::Integer { min, max },
        0.25,
    );
    assert_eq!(ui.numeric().step, 1.0);

    for (key, expected) in [
        (Arrow(Up), Some(min + 5)),
        (PageUp, Some(min + 15)),
        (PageUp, Some(max)),
        (Arrow(Up), None),
        (Arrow(Down), Some(max - 1)),
        (PageDown, Some(min + 9)),
        (Home, Some(min)),
        (PageDown, None),
        (End, Some(max)),
    ] {
        assert!(ui.key(key).consumed);
        assert_eq!(ui.tree.focused(), Some(ui.id));
        if let Some(value) = expected {
            ui.assert_commit(UiValue::I64(value), ChangeSource::Keyboard);
            ui.assert_label(&value.to_string());
        } else {
            assert!(ui.actions().is_empty());
        }
    }
    let request = SemanticActionRequest::new(&ui.tree, ui.id, SemanticsActions::DECREMENT, None);
    assert!(
        ui.widgets
            .run_semantic_action(&mut ui.tree, ui.root, request)
    );
    ui.assert_commit(UiValue::I64(max - 1), ChangeSource::Programmatic);
}

#[test]
fn float_repeat_and_bounds_update_spinbutton_semantics() {
    let range = NumberRange::Float {
        min: 0.25,
        max: 4.25,
    };
    let mut ui = NumberUi::new(UiValue::F64(1.0), range, -0.125);
    let numeric = ui.numeric();
    assert_eq!(
        (numeric.min, numeric.max, numeric.step),
        (0.25, 4.25, 0.125)
    );

    for (key, value) in [
        (KeyCode::Arrow(NavDirection::Up), 1.125),
        (KeyCode::PageUp, 2.375),
        (KeyCode::PageDown, 1.125),
        (KeyCode::Arrow(NavDirection::Down), 1.0),
        (KeyCode::Home, 0.25),
        (KeyCode::End, 4.25),
    ] {
        let response = ui.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Modifiers::default()),
            repeat: true,
        });
        assert!(response.consumed);
        ui.assert_commit(UiValue::F64(value), ChangeSource::Keyboard);
        assert_eq!(ui.numeric().value, value);
    }

    assert!(ui.widgets.set_value(&mut ui.tree, ui.id, UiValue::Null));
    assert!(ui.key(KeyCode::PageDown).consumed);
    assert!(ui.actions().is_empty());
    ui.assert_label("—");
    assert!(ui.key(KeyCode::Home).consumed);
    ui.assert_commit(UiValue::F64(0.25), ChangeSource::Keyboard);
    assert_eq!(ui.numeric().value, 0.25);
}

#[test]
fn runtime_home_and_end_only_use_finite_endpoints() {
    for (min, max, home, end) in [
        (f64::INFINITY, 20.0, None, Some(20.0)),
        (5.0, f64::NAN, Some(5.0), None),
        (f64::MIN, f64::MAX, Some(f64::MIN), Some(f64::MAX)),
    ] {
        let mut ui = NumberUi::new(UiValue::F64(10.0), NumberRange::Float { min, max }, 1.0);
        let mut displayed = 10.0;
        for (key, endpoint) in [(KeyCode::Home, home), (KeyCode::End, end)] {
            assert!(ui.key(key).consumed);
            if let Some(value) = endpoint {
                ui.assert_commit(UiValue::F64(value), ChangeSource::Keyboard);
                displayed = value;
            } else {
                assert!(ui.actions().is_empty());
            }
            assert_eq!(ui.numeric().value, displayed);
        }
        assert!(ui.numeric().is_valid());
    }
}

#[test]
fn authored_home_and_end_keep_track_of_omitted_integer_endpoints() {
    let (mut ui, _store, _mount, _) =
        NumberUi::authored(UiValue::I64(10), None, Some(UiValue::I64(i64::MAX)));
    assert!(ui.key(KeyCode::Home).consumed);
    assert!(ui.actions().is_empty());
    ui.assert_label("10 px");
    assert!(ui.key(KeyCode::End).consumed);
    ui.assert_commit(UiValue::I64(i64::MAX), ChangeSource::Keyboard);
    ui.assert_label("9223372036854775807 px");
}

#[test]
fn arrow_modifiers_scale_runtime_and_authored_steps() {
    let mut runtime = NumberUi::with_format(
        UiValue::F64(0.0),
        NumberRange::float(None, None),
        1.0,
        NumberFormat {
            step: Some(2.0),
            ..NumberFormat::default()
        },
    );
    let (mut authored, _store, _mount, _) = NumberUi::authored(UiValue::F64(0.0), None, None);
    for ui in [&mut runtime, &mut authored] {
        for edge in [KeyCode::Home, KeyCode::End] {
            assert!(ui.key(edge).consumed);
            assert!(ui.actions().is_empty());
        }
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };
        for (direction, modifiers, expected) in [
            (NavDirection::Up, shift, 0.2),
            (NavDirection::Down, shift, 0.0),
            (NavDirection::Up, alt, 20.0),
            (NavDirection::Down, alt, 0.0),
        ] {
            assert!(
                ui.modified_key(KeyCode::Arrow(direction), modifiers)
                    .consumed
            );
            ui.assert_commit(UiValue::F64(expected), ChangeSource::Keyboard);
            assert_eq!(ui.numeric().value, expected);
        }
        assert!(ui.modified_key(KeyCode::PageUp, shift).consumed);
        ui.assert_commit(UiValue::F64(20.0), ChangeSource::Keyboard);
        let _ = ui.modified_key(KeyCode::Arrow(NavDirection::Down), Modifiers::PRIMARY);
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn integer_arrow_modifiers_keep_the_base_exact() {
    let base = (1_i64 << 53) + 1;
    let mut ui = NumberUi::with_format(
        UiValue::I64(base),
        NumberRange::integer(None, None),
        1.0,
        NumberFormat {
            step: Some(15.0),
            ..NumberFormat::default()
        },
    );
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    assert!(
        ui.modified_key(KeyCode::Arrow(NavDirection::Up), shift)
            .consumed
    );
    ui.assert_commit(UiValue::I64(base + 2), ChangeSource::Keyboard);
    assert!(
        ui.modified_key(KeyCode::Arrow(NavDirection::Down), alt)
            .consumed
    );
    ui.assert_commit(UiValue::I64(base - 148), ChangeSource::Keyboard);
}

#[test]
fn integer_fine_arrow_keys_commit_one_unit_after_ten_steps_and_reset() {
    let base = (1_i64 << 53) + 1;
    let mut ui = NumberUi::new(UiValue::I64(base), NumberRange::integer(None, None), 1.0);
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let press = |ui: &mut NumberUi, direction| {
        assert!(ui.modified_key(KeyCode::Arrow(direction), shift).consumed);
    };
    let wait = |ui: &mut NumberUi, direction, count| {
        for _ in 0..count {
            press(ui, direction);
            assert!(ui.actions().is_empty());
        }
    };
    wait(&mut ui, NavDirection::Up, 9);
    press(&mut ui, NavDirection::Up);
    ui.assert_commit(UiValue::I64(base + 1), ChangeSource::Keyboard);

    wait(&mut ui, NavDirection::Up, 9);
    wait(&mut ui, NavDirection::Down, 9);
    press(&mut ui, NavDirection::Down);
    ui.assert_commit(UiValue::I64(base), ChangeSource::Keyboard);

    wait(&mut ui, NavDirection::Up, 9);
    let _ = ui.key(KeyCode::PageUp);
    ui.assert_commit(UiValue::I64(base + 10), ChangeSource::Keyboard);
    wait(&mut ui, NavDirection::Up, 9);
    let _ = ui.key(KeyCode::Escape);
    wait(&mut ui, NavDirection::Up, 9);
    press(&mut ui, NavDirection::Up);
    ui.assert_commit(UiValue::I64(base + 11), ChangeSource::Keyboard);
}

#[test]
fn disabled_and_read_only_numbers_keep_their_value() {
    let mut ui = NumberUi::new(
        UiValue::I64(10),
        NumberRange::Integer { min: 0, max: 100 },
        1.0,
    );
    for state in [PseudoState::READ_ONLY, PseudoState::DISABLED] {
        ui.tree.set_pseudo_state(ui.root, state, true);
        if state == PseudoState::READ_ONLY {
            assert_eq!(ui.tree.focused(), Some(ui.id));
        }
        let _ = ui.key(KeyCode::Arrow(NavDirection::Up));
        let _ = ui.modified_key(
            KeyCode::Arrow(NavDirection::Down),
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        let _ = ui.key(KeyCode::PageDown);
        let _ = ui.key(KeyCode::End);
        ui.modifiers(true, false);
        let _ = ui.mouse(PointerPhase::Down(PointerButton::Primary), 10.0);
        assert_ne!(
            ui.mouse(PointerPhase::Move([10.0, 0.0]), 20.0).pointer_lock,
            Some(true)
        );
        let _ = ui.mouse(PointerPhase::Up(PointerButton::Primary), 20.0);
        assert!(ui.actions().is_empty());
        assert_eq!(ui.numeric().value, 10.0);
        ui.assert_label("10");
        ui.tree.set_pseudo_state(ui.root, state, false);
    }
}

#[test]
fn numeric_keys_leave_text_and_composition_with_the_editor() {
    let mut ui = NumberUi::new(
        UiValue::I64(12),
        NumberRange::Integer { min: 0, max: 100 },
        1.0,
    );
    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.send(InputEvent::TextCommit("34".into())).consumed);
    let _ = ui.key(KeyCode::Arrow(NavDirection::Up));
    let _ = ui.modified_key(
        KeyCode::Arrow(NavDirection::Up),
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    let _ = ui.key(KeyCode::PageDown);
    let _ = ui.key(KeyCode::End);
    assert!(ui.tree.is_text_editing(ui.id));
    ui.assert_label("34");

    assert!(
        ui.send(InputEvent::ImePreedit {
            text: "５".into(),
            selection_utf16: None
        })
        .consumed
    );
    let marked = ui.tree.marked_range_utf16(ui.id);
    assert!(marked.is_some());
    assert!(ui.key(KeyCode::Home).consumed);
    assert_eq!(ui.tree.marked_range_utf16(ui.id), marked);
    assert!(ui.key(KeyCode::Escape).consumed);
    assert!(ui.tree.is_text_editing(ui.id));
    assert!(ui.tree.marked_range_utf16(ui.id).is_none());
    ui.assert_label("34");
    assert!(ui.key(KeyCode::Escape).consumed);
    assert!(!ui.tree.is_text_editing(ui.id));
    ui.assert_label("12");
    assert_eq!(
        ui.actions()
            .into_iter()
            .map(|(phase, mode, _)| (phase, mode))
            .collect::<Vec<_>>(),
        [
            (EditPhase::Begin, EditMode::Absolute(UiValue::I64(12))),
            (EditPhase::Live, EditMode::Absolute(UiValue::I64(34))),
            (EditPhase::Cancel, EditMode::Absolute(UiValue::I64(12))),
        ]
    );
}

#[test]
fn scrub_precision_uses_each_motion_sample_and_keeps_one_commit() {
    let mut ui = NumberUi::new(
        UiValue::F64(10.0),
        NumberRange::Float {
            min: 0.0,
            max: 100.0,
        },
        1.0,
    );
    ui.tree.set_gesture_slop(GestureSlop {
        mouse: 8.0,
        ..GestureSlop::default()
    });
    let _ = ui.mouse(PointerPhase::Move([0.0; 2]), 10.0);
    assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::EwResize);
    ui.modifiers(true, false);
    assert!(
        ui.mouse(PointerPhase::Down(PointerButton::Primary), 10.0)
            .consumed
    );
    assert_eq!(
        ui.mouse(PointerPhase::Move([5.0, 0.0]), 15.0).pointer_lock,
        None
    );
    assert!(ui.actions().is_empty());

    let edit = |phase, value| {
        (
            phase,
            EditMode::Absolute(UiValue::F64(value)),
            ChangeSource::Mouse,
        )
    };
    ui.modifiers(false, true);
    assert!(ui.actions().is_empty());
    assert_eq!(
        ui.mouse(PointerPhase::Move([5.0, 0.0]), 20.0).pointer_lock,
        Some(true)
    );
    assert_eq!(
        ui.actions(),
        [edit(EditPhase::Begin, 10.0), edit(EditPhase::Live, 30.0)]
    );
    assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::EwResize);
    ui.assert_label("30");
    let _ = ui.key(KeyCode::PageUp);
    assert!(ui.actions().is_empty());

    let mut x = 20.0;
    for (shift, alt, dx, expected) in [
        (true, false, 10.0, 31.0),
        (false, true, 1.0, 41.0),
        (false, false, -2.0, 39.0),
        (true, true, 2.0, 41.0),
    ] {
        ui.modifiers(shift, alt);
        assert!(ui.actions().is_empty());
        x += dx;
        assert!(ui.mouse(PointerPhase::Move([dx, 0.0]), x).consumed);
        assert_eq!(ui.actions(), [edit(EditPhase::Live, expected)]);
    }
    assert_eq!(
        ui.mouse(PointerPhase::Up(PointerButton::Primary), x)
            .pointer_lock,
        Some(false)
    );
    assert_eq!(ui.actions(), [edit(EditPhase::Commit, 41.0)]);
    assert_eq!(ui.numeric().value, 41.0);
    assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::EwResize);
}

#[test]
fn fine_integer_scrub_accumulates_substeps_and_escape_restores_the_base() {
    let mut ui = NumberUi::new(
        UiValue::I64(10),
        NumberRange::Integer { min: 0, max: 100 },
        1.0,
    );
    let edit = |phase, value| {
        (
            phase,
            EditMode::Absolute(UiValue::I64(value)),
            ChangeSource::Mouse,
        )
    };
    ui.modifiers(true, false);
    let _ = ui.mouse(PointerPhase::Down(PointerButton::Primary), 10.0);
    assert_eq!(
        ui.mouse(PointerPhase::Move([4.0, 0.0]), 14.0).pointer_lock,
        Some(true)
    );
    assert_eq!(ui.actions(), [edit(EditPhase::Begin, 10)]);
    let _ = ui.mouse(PointerPhase::Move([2.0, 0.0]), 16.0);
    assert!(ui.actions().is_empty());
    let _ = ui.mouse(PointerPhase::Move([4.0, 0.0]), 20.0);
    assert_eq!(ui.actions(), [edit(EditPhase::Live, 11)]);
    assert_eq!(ui.key(KeyCode::Escape).pointer_lock, Some(false));
    assert_eq!(ui.actions(), [edit(EditPhase::Cancel, 10)]);
    ui.assert_label("10");
}

#[test]
fn releasing_on_the_crossing_sample_commits_the_signed_threshold_remainder() {
    for (movement, remainder) in [(-20.0, -16.0), (20.0, 16.0), (4.0, 0.0)] {
        let mut ui = NumberUi::new(UiValue::F64(0.0), NumberRange::float(None, None), 1.0);
        let start = 50.0;
        let _ = ui.mouse(PointerPhase::Down(PointerButton::Primary), start);
        assert_eq!(
            ui.mouse(PointerPhase::Move([movement, 0.0]), start + movement)
                .pointer_lock,
            Some(true)
        );
        assert_eq!(
            ui.mouse(PointerPhase::Up(PointerButton::Primary), start + movement)
                .pointer_lock,
            Some(false)
        );
        let transactions = ui
            .tree
            .pending_actions()
            .iter()
            .map(|action| match action {
                UiAction::SetPath { tx, .. } => *tx,
                _ => panic!("unexpected action: {action:?}"),
            })
            .collect::<Vec<_>>();
        assert!(transactions.iter().all(|tx| *tx == transactions[0]));
        let edit = |phase, value| {
            (
                phase,
                EditMode::Absolute(UiValue::F64(value)),
                ChangeSource::Mouse,
            )
        };
        let mut expected = vec![edit(EditPhase::Begin, 0.0)];
        if remainder != 0.0 {
            expected.push(edit(EditPhase::Live, remainder));
        }
        expected.push(edit(EditPhase::Commit, remainder));
        assert_eq!(ui.actions(), expected);
        assert_eq!(ui.numeric().value, remainder);
    }
}

#[test]
fn authored_handle_scrubs_with_the_capture_targets_cursor_and_relative_motion() {
    let (mut ui, _store, _mount, handle) = NumberUi::authored(UiValue::I64(10), None, None);
    let mouse = PointerId::Mouse;
    ui.tree.set_gesture_slop(GestureSlop {
        mouse: 8.0,
        ..GestureSlop::default()
    });
    let bounds = ui.tree.visual_bounds(handle).unwrap();
    let point = [bounds.x + 4.0, bounds.y + 4.0];
    let crossed = [point[0] + 9.0, point[1]];
    let _ = ui.send(PointerPhase::Move([0.0; 2]).at(mouse, point));
    assert_eq!(ui.tree.cursor_icon(mouse), CursorIcon::EwResize);
    let press = ui.send(PointerPhase::Down(PointerButton::Primary).at(mouse, point));
    assert_eq!(press.target, Some(handle));
    let response = ui.send(PointerPhase::Move([9.0, 0.0]).at(mouse, crossed));
    assert_eq!(response.pointer_lock, Some(true));
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, ui.id);
    assert_eq!(ui.tree.cursor_icon(mouse), CursorIcon::EwResize);
    assert!(!ui.tree.pointer_lock_hides_cursor(mouse));
    let edit = |phase, value| {
        (
            phase,
            EditMode::Absolute(UiValue::I64(value)),
            ChangeSource::Mouse,
        )
    };
    assert_eq!(
        ui.actions(),
        [edit(EditPhase::Begin, 10), edit(EditPhase::Live, 11)]
    );
    ui.assert_label("11 px");

    let outside = [220.0, crossed[1]];
    let response = ui.send(PointerPhase::Move([3.0, 0.0]).at(mouse, outside));
    assert_eq!(response.target, Some(ui.id));
    assert_eq!(ui.actions(), [edit(EditPhase::Live, 14)]);
    ui.tree
        .node_mut(ui.id)
        .unwrap()
        .edit_style(|style| style.cursor = Some(CursorIcon::ColResize))
        .unwrap();
    assert_eq!(ui.tree.cursor_icon(mouse), CursorIcon::ColResize);
    let input = ui.tree.visual_bounds(ui.id).unwrap();
    let resolver = |id, local: [f32; 2]| {
        assert_eq!(id, ui.id);
        assert_eq!(local, [outside[0] - input.x, outside[1] - input.y]);
        Some(CursorIcon::Help)
    };
    assert_eq!(
        ui.tree.cursor_icon_with(mouse, Some(&resolver)),
        CursorIcon::Help
    );
    let mut node = ui.tree.node_mut(ui.id).unwrap();
    node.edit_style(|style| style.cursor = None).unwrap();
    node.set_cursor(None).unwrap();
    assert_eq!(ui.tree.cursor_icon(mouse), CursorIcon::Grabbing);

    let response = ui.send(PointerPhase::Up(PointerButton::Primary).at(mouse, outside));
    assert_eq!(response.pointer_lock, Some(false));
    assert_eq!(ui.actions(), [edit(EditPhase::Commit, 14)]);
    ui.assert_label("14 px");
}

#[test]
fn authored_number_projects_its_range_fill_and_can_hide_the_scrub_cursor() {
    let (mut ui, mut store, mut mount, _) =
        NumberUi::authored(0.25.into(), Some(0.0.into()), Some(1.0.into()));
    let fill = ui.tree.find_by_key(ui.root, "fill").unwrap();
    let width = |ui: &NumberUi| ui.tree.style(fill).unwrap().width;
    assert_eq!(width(&ui), Length::Percent(25.0));
    assert_eq!(ui.tree.style(ui.id).unwrap().overflow_x, Overflow::Clip);

    assert!(ui.widgets.set_value(&mut ui.tree, ui.id, UiValue::Null));
    assert_eq!(width(&ui), Length::Percent(0.0));
    assert!(ui.widgets.set_value(&mut ui.tree, ui.id, 0.25.into()));

    let hide = store.path("hide_scrub_cursor");
    assert!(store.set(hide, UiValue::Bool(true)));
    mount.flush(&mut ui.tree, &mut store).unwrap();
    let delta = mount.take_delta(&mut store);
    ui.widgets.sync_mount(&mut ui.tree, &store, &mount, &delta);
    ui.widgets.sync_store(&mut ui.tree, &store);
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([200.0, 80.0])));

    ui.mouse(PointerPhase::Down(PointerButton::Primary), 10.0);
    assert_eq!(
        ui.mouse(PointerPhase::Move([20.0, 0.0]), 30.0).pointer_lock,
        Some(true)
    );
    assert!(ui.tree.pointer_lock_hides_cursor(PointerId::Mouse));
    assert_eq!(width(&ui), Length::Percent(100.0));
    assert_eq!(ui.key(KeyCode::Escape).pointer_lock, Some(false));
    assert!(!ui.tree.pointer_lock_hides_cursor(PointerId::Mouse));
    assert_eq!(width(&ui), Length::Percent(25.0));

    let maximum = store.find_path("maximum").unwrap();
    assert!(store.set(maximum, UiValue::Null));
    mount.flush(&mut ui.tree, &mut store).unwrap();
    let delta = mount.take_delta(&mut store);
    ui.widgets.sync_mount(&mut ui.tree, &store, &mount, &delta);
    ui.widgets.sync_store(&mut ui.tree, &store);
    assert_eq!(width(&ui), Length::Percent(0.0));
}

#[test]
fn studio_scrub_continues_when_the_authored_fill_is_removed_and_readded() {
    let (mut ui, mut store, mut mount, _) = NumberUi::studio_scrub_number();
    let scrub = ui.tree.find_by_key(ui.root, "scrub").unwrap();
    let original_fill = ui.widgets.part(scrub, "fill").unwrap();
    assert_eq!(
        ui.tree.style(original_fill).unwrap().width,
        Length::Percent(25.0)
    );
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    ui.mouse(PointerPhase::Down(button), 60.0);
    assert_eq!(
        ui.mouse(PointerPhase::Move([20.0, 0.0]), 80.0).pointer_lock,
        Some(true)
    );
    assert!(ui.tree.pointer_lock_hides_cursor(pointer));
    assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, ui.id);
    assert_eq!(
        ui.actions(),
        [
            (
                EditPhase::Begin,
                EditMode::Absolute(25.0.into()),
                ChangeSource::Mouse
            ),
            (
                EditPhase::Live,
                EditMode::Absolute(41.0.into()),
                ChangeSource::Mouse
            ),
        ]
    );

    let maximum = store.find_path("maximum").unwrap();
    assert!(store.set(maximum, UiValue::Null));
    ui.flush_authored(&mut store, &mut mount);
    assert!(ui.tree.kind(original_fill).is_none());
    assert!(ui.widgets.part(scrub, "fill").is_none());
    assert!(ui.tree.pointer_lock_hides_cursor(pointer));
    assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, ui.id);
    assert_eq!(ui.tree.take_pointer_lock_request(), None);
    assert!(ui.actions().is_empty());

    ui.mouse(PointerPhase::Move([10.0, 0.0]), 80.0);
    assert_eq!(
        ui.actions(),
        [(
            EditPhase::Live,
            EditMode::Absolute(51.0.into()),
            ChangeSource::Mouse
        )]
    );
    assert!(store.set(maximum, 100.0.into()));
    ui.flush_authored(&mut store, &mut mount);
    let replacement = ui.widgets.part(scrub, "fill").unwrap();
    assert_ne!(replacement, original_fill);
    assert_eq!(
        ui.tree.style(replacement).unwrap().width,
        Length::Percent(51.0)
    );
    assert_eq!(
        ui.mouse(PointerPhase::Up(button), 80.0).pointer_lock,
        Some(false)
    );
    ui.assert_commit(51.0.into(), ChangeSource::Mouse);
    assert!(ui.tree.pointer_capture(pointer).is_none());
}

#[test]
fn rebuilding_an_authored_number_releases_only_its_own_hidden_capture() {
    for transfer_capture in [false, true] {
        let (mut ui, mut store, mut mount, handle) = NumberUi::studio_scrub_number();
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        ui.mouse(PointerPhase::Down(button), 60.0);
        assert_eq!(
            ui.mouse(PointerPhase::Move([20.0, 0.0]), 80.0).pointer_lock,
            Some(true)
        );
        assert!(ui.tree.pointer_lock_hides_cursor(pointer));
        assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, ui.id);
        ui.actions();

        let scrub_label = store.find_path("scrub_label").unwrap();
        assert!(store.set(scrub_label, "".into()));
        mount.flush(&mut ui.tree, &mut store).unwrap();
        assert!(ui.tree.kind(handle).is_none());
        assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, ui.id);

        let next = ui.tree.find_by_key(ui.root, "next").unwrap();
        if transfer_capture {
            assert!(ui.tree.release_pointer_capture(pointer, ui.id));
            assert!(ui.tree.capture_pointer(PointerCapture {
                id: pointer,
                button,
                target: next,
                pointer_lock: true,
                cancel_on_escape: false,
            }));
            assert_eq!(ui.tree.take_pointer_lock_request(), Some(true));
        }

        let delta = mount.take_delta(&mut store);
        ui.widgets.sync_mount(&mut ui.tree, &store, &mount, &delta);
        assert_eq!(
            ui.actions(),
            [(
                EditPhase::Cancel,
                EditMode::Absolute(25.0.into()),
                ChangeSource::Programmatic
            )]
        );
        if transfer_capture {
            assert_eq!(ui.tree.pointer_capture(pointer).unwrap().target, next);
            assert_eq!(ui.tree.take_pointer_lock_request(), None);
        } else {
            assert!(ui.tree.pointer_capture(pointer).is_none());
            assert!(!ui.tree.pointer_lock_hides_cursor(pointer));
            assert_eq!(ui.tree.take_pointer_lock_request(), Some(false));
            ui.mouse(PointerPhase::Up(button), 80.0);
            assert!(ui.actions().is_empty());
        }
    }
}

#[test]
fn authored_expressions_commit_on_enter_or_blur_with_optional_units() {
    let edit = |phase, value| {
        (
            phase,
            EditMode::Absolute(UiValue::F64(value)),
            ChangeSource::Keyboard,
        )
    };
    for bare in [false, true] {
        let (mut ui, _store, _mount, _) =
            NumberUi::mount_number(UiValue::F64(0.0), None, None, bare);
        let mut current = 0.0;
        for (key, expression, expected) in [
            (KeyCode::Enter, "360/3 px", 120.0),
            (KeyCode::Tab, " -( +12.5 * (2 - 6) ) + .5 ", 50.5),
            (KeyCode::Enter, "90 - 15 - 5", 70.0),
        ] {
            ui.type_draft(expression);
            assert_eq!(
                ui.actions(),
                [
                    edit(EditPhase::Begin, current),
                    edit(EditPhase::Live, expected)
                ]
            );
            assert!(ui.key(key).consumed);
            ui.assert_commit(UiValue::F64(expected), ChangeSource::Keyboard);
            ui.assert_label(&format!("{expected} px"));
            assert!(!ui.tree.is_text_editing(ui.id));
            current = expected;
        }
    }
}

#[test]
fn runtime_integer_arithmetic_keeps_large_values_and_checks_fractional_results() {
    let mut ui = NumberUi::new(UiValue::I64(42), NumberRange::integer(None, None), 1.0);
    let edit = |phase, value| {
        (
            phase,
            EditMode::Absolute(UiValue::I64(value)),
            ChangeSource::Keyboard,
        )
    };
    let expected = 9_007_199_254_740_994;
    ui.type_draft("(9007199254740993 / 10 + .05 + .05) * 10");
    assert_eq!(
        ui.actions(),
        [edit(EditPhase::Begin, 42), edit(EditPhase::Live, expected)]
    );
    assert!(ui.key(KeyCode::Enter).consumed);
    ui.assert_commit(UiValue::I64(expected), ChangeSource::Keyboard);
    ui.assert_label("9007199254740994");

    ui.type_draft("3/2");
    assert!(ui.key(KeyCode::Tab).consumed);
    assert!(ui.actions().is_empty());
    assert_eq!(
        ui.widgets.number_feedback(ui.id).next(),
        Some(&NumberFeedback::InvalidInteger)
    );
    assert_eq!(ui.numeric().value, expected as f64);
}

#[test]
fn invalid_arithmetic_preserves_the_committed_number() {
    let mut ui = NumberUi::new(UiValue::F64(42.0), NumberRange::float(None, None), 1.0);
    let nested = format!("{}1{}", "(".repeat(40), ")".repeat(40));
    let too_long = format!("{}1", "1+".repeat(256));
    for expression in [
        "8 / -0.0",
        "1e309",
        "1e308 * 10 / 10",
        "NaN",
        "2*(3 +)",
        "(3 + 4",
        "2(3)",
        "2 cm",
        "4.3.2",
        nested.as_str(),
        too_long.as_str(),
    ] {
        ui.type_draft(expression);
        assert!(ui.key(KeyCode::Enter).consumed, "{expression}");
        assert!(ui.tree.is_text_editing(ui.id), "{expression}");
        ui.assert_label(expression);
        assert_eq!(
            ui.widgets.number_feedback(ui.id).next(),
            Some(&NumberFeedback::InvalidNumber)
        );
        assert!(ui.actions().is_empty(), "{expression}");
        assert_eq!(ui.numeric().value, 42.0);
        assert!(ui.key(KeyCode::Escape).consumed);
        ui.assert_label("42");
    }
    ui.type_draft("12.5 * 2");
    assert_eq!(ui.actions().len(), 2);
    assert!(ui.send(InputEvent::TextCommit(" / 0".into())).consumed);
    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.actions().is_empty());
    assert!(ui.key(KeyCode::Tab).consumed);
    assert_eq!(
        ui.actions(),
        [(
            EditPhase::Cancel,
            EditMode::Absolute(UiValue::F64(42.0)),
            ChangeSource::Keyboard
        )]
    );
    assert!(!ui.tree.is_text_editing(ui.id));
    assert_eq!(ui.numeric().value, 42.0);
    ui.assert_label("12.5 * 2 / 0");
}

#[test]
fn valid_typed_values_preview_once_and_commit_on_blur() {
    let mut ui = NumberUi::new(
        UiValue::F64(0.2),
        NumberRange::Float { min: 0.0, max: 1.0 },
        0.025,
    );
    assert!(ui.key(KeyCode::Enter).consumed);
    for (draft, expected) in [("0.5", 0.5), ("0.75", 0.75)] {
        let len = ui.tree.text_edit(ui.id).unwrap().draft().len();
        assert!(ui.tree.set_text_selection_utf16(ui.id, [0, len]));
        assert!(ui.send(InputEvent::TextCommit(draft.into())).consumed);
        let mut phases = Vec::new();
        if expected == 0.5 {
            phases.push((
                EditPhase::Begin,
                EditMode::Absolute(UiValue::F64(0.2)),
                ChangeSource::Keyboard,
            ));
        }
        phases.push((
            EditPhase::Live,
            EditMode::Absolute(UiValue::F64(expected)),
            ChangeSource::Keyboard,
        ));
        assert_eq!(ui.actions(), phases);
        assert!(
            ui.widgets
                .set_value(&mut ui.tree, ui.id, UiValue::F64(expected))
        );
        assert!(ui.tree.semantic_node(ui.id).unwrap().description.is_none());
        assert!(ui.key(KeyCode::Arrow(NavDirection::Left)).consumed);
        assert!(ui.actions().is_empty());
    }
    assert!(ui.key(KeyCode::Tab).consumed);
    assert_ne!(ui.tree.focused(), Some(ui.id));
    assert_eq!(
        ui.actions(),
        [(
            EditPhase::Commit,
            EditMode::Absolute(UiValue::F64(0.75)),
            ChangeSource::Keyboard
        )]
    );
    ui.assert_label("0.75");
}

#[test]
fn disabling_or_locking_a_typed_number_cancels_live_work_and_clears_invalid_feedback() {
    for state in [PseudoState::DISABLED, PseudoState::READ_ONLY] {
        let mut ui = NumberUi::new(
            UiValue::F64(0.2),
            NumberRange::Float { min: 0.0, max: 1.0 },
            0.025,
        );
        let feedback = ui
            .tree
            .spawn(NodeKind::Text("".into()), NodeStyle::default());
        assert!(
            ui.widgets
                .set_number_feedback_label(&mut ui.tree, ui.id, feedback)
        );
        assert!(ui.key(KeyCode::Enter).consumed);
        assert!(ui.send(InputEvent::TextCommit("0.5".into())).consumed);
        assert_eq!(
            ui.actions()
                .iter()
                .map(|(phase, _, _)| *phase)
                .collect::<Vec<_>>(),
            [EditPhase::Begin, EditPhase::Live]
        );
        assert!(ui.send(InputEvent::TextCommit(".7".into())).consumed);
        assert!(ui.actions().is_empty());
        assert!(ui.tree.pseudo_state(ui.id).contains(PseudoState::INVALID));
        assert_eq!(
            ui.tree.kind(feedback),
            Some(&NodeKind::Text("Enter a valid number.".into()))
        );
        ui.tree.set_pseudo_state(ui.id, state, true);
        ui.widgets.prune(&mut ui.tree);
        assert_eq!(
            ui.actions(),
            [(
                EditPhase::Cancel,
                EditMode::Absolute(UiValue::F64(0.2)),
                ChangeSource::Programmatic
            )]
        );
        assert!(!ui.tree.is_text_editing(ui.id));
        assert!(!ui.tree.pseudo_state(ui.id).contains(PseudoState::INVALID));
        assert_eq!(ui.tree.kind(feedback), Some(&NodeKind::Text("".into())));
        ui.assert_label("0.2");
    }
}

#[test]
fn touch_number_scrub_wins_against_ancestor_scroll() {
    use fret_core::layout::Overflow;
    let mut ui = NumberUi::new(
        UiValue::I64(10),
        NumberRange::Integer { min: 0, max: 100 },
        1.0,
    );
    ui.tree
        .node_mut(ui.id)
        .and_then(|mut node| node.edit_style(|style| style.flex_shrink = 0.0))
        .unwrap();
    ui.tree
        .node_mut(ui.root)
        .and_then(|mut node| node.edit_style(|s| s.overflow_y = Overflow::Scroll))
        .unwrap();
    ui.tree
        .spawn_child(
            ui.root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.height = Length::Px(200.0);
                s.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([200.0, 80.0])));
    assert!(ui.tree.scroll_limit(ui.root)[1] > 0.0);
    assert!(ui.tree.set_scroll_offset(ui.root, [0.0, 12.0]));
    let finger = PointerId::Touch(7);
    assert!(
        ui.send(PointerPhase::Down(PointerButton::Primary).at(finger, [40.0, 15.0]))
            .consumed
    );
    assert!(
        ui.send(PointerPhase::Move([20.0, 15.0]).at(finger, [60.0, 30.0]))
            .consumed
    );
    assert_eq!(
        ui.tree.pointer_capture(finger).map(|c| c.target),
        Some(ui.id)
    );
    assert_eq!(ui.tree.scroll_offset(ui.root), [0.0, 12.0]);
    assert_eq!(ui.numeric().value, 24.0);
    assert!(
        ui.send(PointerPhase::Move([20.0, 15.0]).at(finger, [80.0, 45.0]))
            .consumed
    );
    assert_eq!(ui.tree.scroll_offset(ui.root), [0.0, 12.0]);
    assert_eq!(ui.numeric().value, 44.0);
    assert_eq!(
        ui.actions()
            .iter()
            .map(|(phase, _, _)| *phase)
            .collect::<Vec<_>>(),
        [EditPhase::Begin, EditPhase::Live, EditPhase::Live]
    );
}
