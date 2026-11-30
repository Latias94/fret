use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, NavDirection, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerId, PseudoState, UiAction, UiTree, UiValue,
    input::{GestureSlop, KeyCode, KeyStroke, Modifiers, PointerPhase},
    layout::{FlexDirection, Length, Size, ViewportMetrics, layout_tree},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsNumeric, SemanticsRole},
};
use fret_widgets::{DragNumber, Primitive, Widgets, primitives::NumberRange};

const PATH: PathId = PathId(7);

struct NumberUi {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
    id: NodeId,
}

impl NumberUi {
    fn new(value: UiValue, range: NumberRange, speed: f32) -> Self {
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
        layout_tree(
            &mut tree,
            ViewportMetrics::new((200.0, 80.0)),
            |_, _, _, _, _| Size::ZERO,
        );
        assert!(tree.set_focus_in(root, id));
        Self {
            tree,
            widgets,
            root,
            id,
        }
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch_input(&mut self.tree, self.root, event)
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Modifiers::default()),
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
        let id = self.id;
        self.tree
            .drain_actions()
            .map(|action| {
                let UiAction::SetPath {
                    source,
                    path,
                    mode,
                    phase,
                    source_kind,
                } = action
                else {
                    panic!("expected a numeric edit, got {action:?}");
                };
                assert_eq!((source, path), (id, PATH));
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
    assert!(ui.widgets.run_semantic_action(
        &mut ui.tree,
        ui.root,
        SemanticActionRequest {
            target: ui.id,
            action: SemanticsActions::DECREMENT,
            numeric: None
        },
    ));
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
    assert!(ui.actions().is_empty());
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
        [edit(EditPhase::Begin, 10.0), edit(EditPhase::Live, 60.5)]
    );
    let _ = ui.key(KeyCode::PageUp);
    assert!(ui.actions().is_empty());

    let mut x = 20.0;
    for (shift, alt, dx, expected) in [
        (true, false, 10.0, 61.5),
        (false, true, 1.0, 71.5),
        (false, false, -2.0, 69.5),
        (true, true, 2.0, 71.5),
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
    assert_eq!(ui.actions(), [edit(EditPhase::Commit, 71.5)]);
    assert_eq!(ui.numeric().value, 71.5);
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
    assert_eq!(ui.actions(), [edit(EditPhase::Live, 11)]);
    assert_eq!(ui.key(KeyCode::Escape).pointer_lock, Some(false));
    assert_eq!(ui.actions(), [edit(EditPhase::Cancel, 10)]);
    ui.assert_label("10");
}
