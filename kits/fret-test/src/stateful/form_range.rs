use std::time::Duration;

use fret_base::{
    ControlId, ControlState, DraftPhase, EditKey, FieldValidationState, ValidationKey, WriteIssue,
    WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputDeviceId, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, NodeKind, PointerButton, PointerId, SeatId, UiAction,
    input::PointerPhase,
    semantics::{Orientation, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, PathId, UiValue, i18n::document_direction, parse_blueprint};

use super::{
    FretTester, Observations,
    fixture::{assert_no_captures, dispatch_device, finish_actor, mount_actor, point},
    key, node,
    runner::{FrameAudit, STEP, STORM_STEP},
};

const FORM: &str = r#"@fret(1)
extern title: String
extern replacement: String
action save(String) = "save"
template Scene {
    form &form {
        key: "form"
        width: 240px
        flex-direction: "column"
        on submit => emit save(title)
        field &field {
            key: "field"
            value <=> title using enter
            required: true
            flex-direction: "column"
            text_area &editor @part(input) {
                key: "editor"
                primary-enter-submit: true
                height: 48px
            }
            text &feedback @part(error) { key: "feedback"; value: ""; height: 24px }
        }
        box &save @part(trigger) { key: "save"; aria-label: "Save"; height: 32px }
    }
}
"#;

const SLIDER: &str = r#"@fret(1)
extern channels: Value
template Scene {
    slider &range {
        key: "range"
        value <=> channels
        min: 0
        max: 100
        step: 5
        min-steps-between-values: 2
        collision: "none"
        width: 250px
        height: 32px
        box &track @part(track) {
            key: "track"
            width: 250px
            height: 32px
            box &lower @part(thumb) { key: "lower"; width: 10px; height: 24px; aria-label: "Lower" }
            box &upper @part(thumb) { key: "upper"; width: 10px; height: 24px; aria-label: "Upper" }
        }
    }
}
"#;

const INITIAL_TITLE: &str = "Draft";
const REPLACEMENT_TITLE: &str = "Reloaded";
const PRIMARY: SeatId = SeatId::PRIMARY;
const PEER: SeatId = SeatId(2);
const MOUSE: InputDeviceId = InputDeviceId(45);
const POINTER: PointerId = PointerId::Mouse;
const BUTTON: PointerButton = PointerButton::Primary;

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    replay_form(mode, frames, observed);
    replay_range(mode, frames, observed);
}

struct Binding {
    node: NodeId,
    id: ControlId,
    path: PathId,
}

impl Binding {
    fn new(ui: &FretTester, name: &str, path: PathId) -> Self {
        let node = node(ui, name);
        let id = ui.base.control(node).expect("mounted control");
        Self { node, id, path }
    }

    fn state<'a>(&self, ui: &'a FretTester) -> &'a ControlState {
        ui.base.state(self.id).expect("live control")
    }

    fn assert_actions(
        &self,
        ui: &mut FretTester,
        edit: EditKey,
        source_kind: ChangeSource,
        expected: &[(EditPhase, UiValue)],
    ) {
        let actions = ui.take_output().actions;
        assert_eq!(actions.len(), expected.len(), "edit actions: {actions:?}");
        for (action, (expected_phase, expected_value)) in actions.iter().zip(expected) {
            assert!(
                matches!(action, UiAction::SetPath {
                    source, path, seat, surface, tx, phase, channel: None,
                    mode: EditMode::Absolute(value), source_kind: origin, ..
                } if *source == self.node && *path == self.path && *seat == edit.seat
                    && *surface == ui.tree.surface_origin(ui.root()) && tx.0 == edit.tx
                    && phase == expected_phase && value == expected_value && *origin == source_kind),
                "expected {expected_phase:?} of {edit:?} with {expected_value:?}, got {action:?}"
            );
            if *expected_phase != EditPhase::Cancel {
                assert_eq!(ui.base.edit_key_for_action(action), Some(edit));
            }
        }
    }

    fn accept(&self, ui: &mut FretTester, edit: EditKey, canonical: UiValue) {
        assert!(ui.store.set(self.path, canonical.clone()));
        let revision = ui.store.revision(self.path).expect("host write revision");
        assert!(acknowledge(
            ui,
            edit,
            WriteOutcome::Accepted {
                canonical,
                revision
            },
        ));
        assert_eq!(self.state(ui).revision(), revision);
        assert_eq!(self.state(ui).edit_key(), None);
    }
}

fn acknowledge(ui: &mut FretTester, edit: EditKey, outcome: WriteOutcome) -> bool {
    ui.base
        .acknowledge_write(&mut ui.tree, &mut ui.store, edit, outcome)
}

fn assert_no_actions(ui: &mut FretTester) {
    let actions = ui.take_output().actions;
    assert!(actions.is_empty(), "unexpected host actions: {actions:?}");
}

struct Form {
    field: Binding,
    root: NodeId,
    editor: NodeId,
    feedback: NodeId,
    submit: NodeId,
}

impl Form {
    fn start_validation(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        stage: &'static str,
    ) -> ValidationKey {
        let validation = ui
            .base
            .begin_field_validation(&mut ui.tree, self.field.id)
            .expect("validation request for the current Field value");
        frames.present(ui, STEP, stage);
        assert_eq!(
            ui.base.field_validation_state(self.field.id),
            Some(&FieldValidationState::Pending(validation))
        );
        for node in [self.field.node, self.root] {
            assert_eq!(ui.tree.state_attr(node, "data-validating"), Some("true"));
        }
        validation
    }

    fn assert_feedback(&self, ui: &FretTester, issue: Option<&WriteRejection>) {
        let editor = ui.tree.semantic_node(self.editor).unwrap();
        assert_eq!(editor.role, SemanticsRole::MultilineTextInput);
        assert_eq!(
            editor.flags.contains(SemanticsFlags::INVALID),
            issue.is_some()
        );
        assert!(
            editor
                .described_by_targets()
                .eq(issue.map(|_| self.feedback))
        );
        assert_eq!(
            ui.tree.semantic_node(self.field.node).unwrap().controls,
            [self.editor]
        );
        let feedback = ui.tree.semantic_node(self.feedback).unwrap();
        assert_eq!(feedback.role, SemanticsRole::Alert);
        assert_eq!(
            feedback.flags.contains(SemanticsFlags::HIDDEN),
            issue.is_none()
        );
        assert_eq!(
            ui.tree.state_attr(self.field.node, "data-error-code"),
            issue.map(|issue| issue.code.as_str())
        );
        let message = issue.map_or("", |issue| issue.message.as_str());
        assert!(
            matches!(ui.tree.kind(self.feedback), Some(NodeKind::Text(text)) if text == message)
        );
    }

    fn assert_text(&self, ui: &FretTester, expected: &str) {
        assert_eq!(ui.tree.text_edit(self.editor).unwrap().draft(), expected);
        assert_eq!(
            ui.tree.semantic_node(self.editor).unwrap().value.as_deref(),
            Some(expected)
        );
    }

    fn assert_submit(&self, ui: &mut FretTester, expected: &str) {
        let actions = ui.take_output().actions;
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger {
                source, action, payload: Some(value), seat: PRIMARY, surface,
                source_kind: ChangeSource::Keyboard, ..
            }] if *source == self.submit && *surface == ui.tree.surface_origin(ui.root())
                && ui.store.action_interner().resolve(*action) == Some("save")
                && value.as_str() == Some(expected)),
            "expected one Form submit with {expected:?}, got {actions:?}"
        );
    }

    fn submit_again(&self, ui: &mut FretTester, frames: &mut FrameAudit<'_>, expected: &str) {
        assert!(ui.tree.set_focus_in(ui.root(), self.submit));
        assert!(ui.dispatch(key(KeyCode::Enter)).consumed);
        frames.present(ui, STEP, "fresh form submit");
        self.assert_submit(ui, expected);
    }
}

fn replay_form(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("form fixture");
    let mut store = DataStore::new();
    let title = store.path("title");
    let replacement = store.path("replacement");
    let initial = UiValue::from(INITIAL_TITLE);
    assert!(store.set(title, initial.clone()));
    assert!(store.set(replacement, REPLACEMENT_TITLE.into()));
    let mut ui = mount_actor(FORM, (300.0, 160.0), store);
    let form = Form {
        field: Binding::new(&ui, "field", title),
        root: node(&ui, "form"),
        editor: node(&ui, "editor"),
        feedback: node(&ui, "feedback"),
        submit: node(&ui, "save"),
    };
    frames.present(&mut ui, STEP, "form baseline");
    form.assert_text(&ui, INITIAL_TITLE);
    form.assert_feedback(&ui, None);

    let old_validation = form.start_validation(&mut ui, frames, "form validates baseline");
    assert!(ui.tree.set_focus_in(ui.root(), form.submit));
    let _ = ui.dispatch(key(KeyCode::Enter));
    frames.present(&mut ui, STEP, "validation blocks form submit");
    assert_no_actions(&mut ui);
    assert_eq!(
        ui.tree.state_attr(form.root, "data-validating"),
        Some("true")
    );

    assert!(ui.tree.set_focus_in(ui.root(), form.editor));
    assert!(
        ui.tree
            .set_text_selection_utf16(form.editor, [0, INITIAL_TITLE.encode_utf16().count()])
    );
    let text = format!("Title {mode:03}");
    assert!(
        ui.dispatch(InputEvent::TextCommit(text.as_str().into()))
            .consumed
    );
    let proposed = UiValue::from(text.as_str());
    let edit = form.field.state(&ui).edit_key().expect("Field draft");
    assert_eq!(edit.seat, PRIMARY);
    form.field.assert_actions(
        &mut ui,
        edit,
        ChangeSource::Keyboard,
        &[
            (EditPhase::Begin, initial.clone()),
            (EditPhase::Live, proposed.clone()),
        ],
    );
    frames.present(&mut ui, STEP, "form draft");
    form.assert_text(&ui, &text);
    assert_eq!(
        ui.tree.state_attr(form.field.node, "data-dirty"),
        Some("true")
    );
    assert_eq!(
        ui.base.field_validation_state(form.field.id),
        Some(&FieldValidationState::Idle)
    );
    assert_eq!(form.field.state(&ui).accepted_value(), &initial);
    validate_draft(&mut ui, &form, old_validation, frames, observed);

    let stroke = KeyStroke::logical(
        KeyCode::Enter,
        ui.tree.shortcut_platform().primary_modifiers(),
    );
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke,
            repeat: false
        })
        .consumed
    );
    form.field.assert_actions(
        &mut ui,
        edit,
        ChangeSource::Keyboard,
        &[(EditPhase::Commit, proposed.clone())],
    );
    frames.present(&mut ui, STEP, "form waits for controlled receipt");
    let state = form.field.state(&ui);
    assert_eq!(state.edit_key(), Some(edit));
    assert_eq!(state.draft_phase(), Some(DraftPhase::AwaitingReceipt));
    assert_eq!(state.draft_value(), Some(&proposed));
    assert_eq!(state.accepted_value(), &initial);
    assert!(
        ui.tree
            .semantic_flags(form.editor)
            .contains(SemanticsFlags::READ_ONLY)
    );
    assert_no_actions(&mut ui);

    let late = WriteOutcome::Accepted {
        canonical: proposed.clone(),
        revision: ui.store.revision(title).unwrap() + 1,
    };
    match mode & 3 {
        0 => {
            form.field.accept(&mut ui, edit, proposed.clone());
            frames.present(&mut ui, STEP, "form accepted receipt");
            form.assert_submit(&mut ui, &text);
            form.assert_text(&ui, &text);
            form.assert_feedback(&ui, None);
            assert_eq!(form.field.state(&ui).accepted_value(), &proposed);
            observed.form_submit_acks += 1;
        }
        1 => {
            let denial = WriteRejection {
                code: "write-denied".into(),
                message: "Title is locked".into(),
            };
            assert!(acknowledge(
                &mut ui,
                edit,
                WriteOutcome::Rejected(denial.clone())
            ));
            frames.present(&mut ui, STEP, "form rejected receipt");
            assert_no_actions(&mut ui);
            let state = form.field.state(&ui);
            assert_eq!(state.issue(), Some(&WriteIssue::Rejected(denial.clone())));
            assert_eq!(state.accepted_value(), &initial);
            assert_eq!(state.draft_phase(), Some(DraftPhase::Editing));
            assert_ne!(state.edit_key().expect("reopened Field draft").tx, edit.tx);
            form.assert_text(&ui, &text);
            form.assert_feedback(&ui, Some(&denial));
            assert!(!acknowledge(&mut ui, edit, late.clone()));
            assert!(ui.dispatch(key(KeyCode::Escape)).consumed);
            frames.present(&mut ui, STEP, "form discards rejected draft");
            form.assert_text(&ui, INITIAL_TITLE);
            form.assert_feedback(&ui, None);
            assert_eq!(ui.store.get(title), Some(&initial));
            observed.form_submit_rejections += 1;
        }
        2 => {
            assert!(ui.tree.set_focus_for_seat(ui.root(), PEER, form.submit));
            let seat = ui.tree.seat_stamp(PRIMARY);
            ui.tree.retire_input_seat(PRIMARY);
            assert!(!ui.tree.is_seat_stamp_live(seat));
            assert_eq!(ui.tree.focused_for_seat(PRIMARY), None);
            assert_eq!(ui.tree.focused_for_seat(PEER), Some(form.submit));
            assert!(ui.tree.set_focus_in(ui.root(), form.editor));
            assert!(!acknowledge(&mut ui, edit, late.clone()));
            frames.present(&mut ui, STEP, "form pending submit loses its seat");
            assert_no_actions(&mut ui);
            assert_eq!(form.field.state(&ui).edit_key(), None);
            assert_eq!(ui.store.get(title), Some(&initial));
            form.assert_text(&ui, INITIAL_TITLE);
            form.submit_again(&mut ui, frames, INITIAL_TITLE);
            observed.form_submit_retirements += 1;
        }
        _ => {
            let editor = ui.tree.occupant_id(form.editor).unwrap();
            let semantic_id = ui.tree.semantics_id(form.editor);
            let rebound = FORM
                .replace("title using enter", "replacement using enter")
                .replace("save(title)", "save(replacement)");
            ui.reload(parse_blueprint(&rebound).unwrap())
                .expect("reload the Form binding");
            frames.present(&mut ui, STEP, "form pending submit loses its binding");
            assert_eq!(ui.base.control(node(&ui, "field")), Some(form.field.id));
            assert_eq!(node(&ui, "editor"), form.editor);
            crate::invariants::assert_retired_identity(&ui.tree, editor, semantic_id);
            assert_eq!(form.field.state(&ui).edit_key(), None);
            assert_eq!(ui.store.get(title), Some(&initial));
            form.assert_text(&ui, REPLACEMENT_TITLE);
            form.assert_feedback(&ui, None);
            assert_no_actions(&mut ui);
            assert!(!acknowledge(&mut ui, edit, late.clone()));
            form.submit_again(&mut ui, frames, REPLACEMENT_TITLE);
            observed.form_submit_retirements += 1;
        }
    }
    assert!(!acknowledge(&mut ui, edit, late));
    frames.present(&mut ui, STEP, "form after stale receipt");
    assert_no_actions(&mut ui);
    assert_eq!(form.field.state(&ui).edit_key(), None);
    assert!(
        !ui.tree
            .semantic_flags(form.editor)
            .contains(SemanticsFlags::READ_ONLY)
    );
    finish_actor(&mut ui, frames);
}

fn validate_draft(
    ui: &mut FretTester,
    form: &Form,
    stale: ValidationKey,
    frames: &mut FrameAudit<'_>,
    observed: &mut Observations,
) {
    let duplicate = WriteRejection {
        code: "duplicate".into(),
        message: "Title is already taken".into(),
    };
    let current = form.start_validation(ui, frames, "form validates draft");
    assert!(
        !ui.base
            .resolve_field_validation(&mut ui.tree, stale, Err(duplicate.clone()))
    );
    assert!(
        ui.base
            .resolve_field_validation(&mut ui.tree, current, Err(duplicate.clone()))
    );
    frames.present(ui, STEP, "form shows validation error");
    assert_eq!(
        ui.base.field_validation_state(form.field.id),
        Some(&FieldValidationState::Invalid(duplicate.clone()))
    );
    form.assert_feedback(ui, Some(&duplicate));
    assert_no_actions(ui);
    observed.form_validation_receipts += 1;

    let retry = form.start_validation(ui, frames, "form retries validation");
    assert!(
        ui.base
            .resolve_field_validation(&mut ui.tree, retry, Ok(()))
    );
    assert!(
        !ui.base
            .resolve_field_validation(&mut ui.tree, retry, Err(duplicate))
    );
    frames.present(ui, STEP, "form clears validation error");
    assert_eq!(
        ui.base.field_validation_state(form.field.id),
        Some(&FieldValidationState::Valid)
    );
    assert_eq!(ui.tree.state_attr(form.root, "data-validating"), None);
    form.assert_feedback(ui, None);
    assert_no_actions(ui);
    observed.form_validation_receipts += 1;
}

struct Slider {
    binding: Binding,
    track: NodeId,
    thumbs: [NodeId; 2],
    seat: SeatId,
}

fn range_value(values: [f64; 2]) -> UiValue {
    UiValue::List(values.map(UiValue::F64).into())
}

impl Slider {
    fn present(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        dt: Duration,
        stage: &'static str,
        displayed: [f64; 2],
    ) {
        frames.present_with_layout(ui, dt, stage, |tree, node, bounds| {
            // In this fixture the 250×32 track is the direct layout parent of each thumb.
            // The cold Taffy solve supplies dimensions. The controller positions the thumbs.
            for (thumb, value) in self.thumbs.into_iter().zip(displayed) {
                if node == thumb {
                    bounds.x =
                        (250.0 - bounds.width) * fraction(value, tree.root_direction().is_rtl());
                    bounds.y = (32.0 - bounds.height) * 0.5;
                }
            }
        });
    }

    fn assert_projection(&self, ui: &FretTester, [lower, upper]: [f64; 2]) {
        assert_eq!(
            self.binding.state(ui).accepted_value(),
            &range_value([lower, upper])
        );
        for (thumb, value, min, max) in [
            (self.thumbs[0], lower, 0.0, upper - 10.0),
            (self.thumbs[1], upper, lower + 10.0, 100.0),
        ] {
            let semantic = ui.tree.semantic_node(thumb).unwrap();
            assert_eq!(semantic.role, SemanticsRole::Slider);
            assert_eq!(semantic.orientation, Some(Orientation::Horizontal));
            assert!(semantic.actions.contains(
                SemanticsActions::SET_VALUE
                    | SemanticsActions::INCREMENT
                    | SemanticsActions::DECREMENT
            ));
            let numeric = semantic.numeric.expect("thumb numeric semantics");
            assert_eq!(
                [numeric.value, numeric.min, numeric.max, numeric.step],
                [value, min, max, 5.0]
            );
        }
    }

    fn step_right(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        before: [f64; 2],
        after: [f64; 2],
        observed: &mut Observations,
    ) {
        assert!(
            ui.dispatch(key(KeyCode::Arrow(NavDirection::Right)))
                .consumed
        );
        let edit = self.binding.state(ui).edit_key().expect("Slider key step");
        assert_eq!(edit.seat, PRIMARY);
        self.binding.assert_actions(
            ui,
            edit,
            ChangeSource::Keyboard,
            &[
                (EditPhase::Begin, range_value(before)),
                (EditPhase::Commit, range_value(after)),
            ],
        );
        self.present(ui, frames, STEP, "range keyboard commit", before);
        assert_eq!(
            self.binding.state(ui).draft_phase(),
            Some(DraftPhase::AwaitingReceipt)
        );
        self.assert_projection(ui, before);
        assert_no_actions(ui);
        self.binding.accept(ui, edit, range_value(after));
        self.present(ui, frames, STEP, "range keyboard receipt", after);
        self.assert_projection(ui, after);
        assert_eq!(ui.store.get(self.binding.path), Some(&range_value(after)));
        assert_no_actions(ui);
        observed.range_commits += 1;
    }

    fn press(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        thumb: NodeId,
        before: [f64; 2],
    ) -> (EditKey, [f32; 2]) {
        let from = point(ui, thumb);
        assert_eq!(ui.tree.hit_test(ui.root(), from), Some(thumb));
        let response = dispatch_device(ui, MOUSE, PointerPhase::Down(BUTTON).at(POINTER, from));
        assert!(response.consumed);
        assert_eq!(response.seat, self.seat);
        let edit = self
            .binding
            .state(ui)
            .edit_key()
            .expect("Slider pointer edit");
        assert_eq!(edit.seat, self.seat);
        self.present(ui, frames, STORM_STEP, "range thumb pressed", before);
        self.binding.assert_actions(
            ui,
            edit,
            ChangeSource::Mouse,
            &[(EditPhase::Begin, range_value(before))],
        );
        assert_eq!(
            ui.tree
                .pointer_capture_for_device(MOUSE, POINTER)
                .unwrap()
                .target,
            thumb
        );
        assert_eq!(ui.tree.focused_for_seat(self.seat), Some(thumb));
        (edit, from)
    }

    fn point_at(&self, ui: &FretTester, value: f64) -> [f32; 2] {
        let track = ui
            .tree
            .visual_bounds(self.track)
            .expect("Slider track bounds");
        assert_eq!([track.width, track.height], [250.0, 32.0]);
        let fraction = fraction(value, ui.tree.root_direction().is_rtl());
        [track.x + 5.0 + 240.0 * fraction, track.y + 16.0]
    }

    fn move_thumb(
        &self,
        ui: &mut FretTester,
        frames: &mut FrameAudit<'_>,
        edit: EditKey,
        from: [f32; 2],
        to: [f32; 2],
        proposed: [f64; 2],
    ) {
        let delta = [to[0] - from[0], to[1] - from[1]];
        assert!(dispatch_device(ui, MOUSE, PointerPhase::Move(delta).at(POINTER, to)).consumed);
        self.present(ui, frames, STORM_STEP, "range drag preview", proposed);
        self.binding.assert_actions(
            ui,
            edit,
            ChangeSource::Mouse,
            &[(EditPhase::Live, range_value(proposed))],
        );
        assert_eq!(
            self.binding.state(ui).draft_phase(),
            Some(DraftPhase::Editing)
        );
        assert_eq!(
            self.binding.state(ui).draft_value(),
            Some(&range_value(proposed))
        );
    }
}

fn fraction(value: f64, rtl: bool) -> f32 {
    (if rtl {
        1.0 - value / 100.0
    } else {
        value / 100.0
    }) as f32
}

fn replay_range(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("dual-thumb Slider fixture");
    let mut store = DataStore::new();
    let channels = store.path("channels");
    let initial = [25.0, 75.0];
    assert!(store.set(channels, range_value(initial)));
    let mut ui = mount_actor(SLIDER, (300.0, 80.0), store);
    let slider = Slider {
        binding: Binding::new(&ui, "range", channels),
        track: node(&ui, "track"),
        thumbs: [node(&ui, "lower"), node(&ui, "upper")],
        seat: if mode & 8 == 0 { PRIMARY } else { PEER },
    };
    ui.tree.set_pointer_device_seat(MOUSE, slider.seat);
    let index = usize::from((mode >> 2) & 1);
    let thumb = slider.thumbs[index];
    slider.present(&mut ui, frames, STEP, "range LTR baseline", initial);
    assert!(!ui.tree.root_direction().is_rtl());
    slider.assert_projection(&ui, initial);
    assert!(ui.tree.set_focus_in(ui.root(), thumb));
    let mut ltr = initial;
    ltr[index] += 5.0;
    slider.step_right(&mut ui, frames, initial, ltr, observed);

    ui.store
        .set_system_locale(Some("ar"), document_direction(Some("ar")));
    slider.present(&mut ui, frames, STEP, "range RTL flip", ltr);
    assert!(ui.tree.root_direction().is_rtl());
    assert_eq!(ui.tree.focused(), Some(thumb));
    slider.assert_projection(&ui, ltr);
    slider.step_right(&mut ui, frames, ltr, initial, observed);

    let (edit, from) = slider.press(&mut ui, frames, thumb, initial);
    let mut preview = initial;
    preview[index] = 50.0;
    let middle = slider.point_at(&ui, 50.0);
    slider.move_thumb(&mut ui, frames, edit, from, middle, preview);
    slider.assert_projection(&ui, initial);

    let (requested, clamped) = if index == 0 {
        (100.0, 65.0)
    } else {
        (0.0, 35.0)
    };
    let end = slider.point_at(&ui, requested);
    preview[index] = clamped;
    slider.move_thumb(&mut ui, frames, edit, middle, end, preview);
    slider.assert_projection(&ui, initial);
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(MOUSE, POINTER)
            .unwrap()
            .target,
        thumb
    );
    assert!(dispatch_device(&mut ui, MOUSE, PointerPhase::Up(BUTTON).at(POINTER, end)).consumed);
    slider.present(&mut ui, frames, STORM_STEP, "range drag commit", initial);
    let committed = range_value(preview);
    slider.binding.assert_actions(
        &mut ui,
        edit,
        ChangeSource::Mouse,
        &[(EditPhase::Commit, committed.clone())],
    );
    assert_eq!(
        slider.binding.state(&ui).draft_phase(),
        Some(DraftPhase::AwaitingReceipt)
    );
    assert_eq!(ui.store.get(channels), Some(&range_value(initial)));
    assert_no_captures(&ui);
    slider.assert_projection(&ui, initial);
    slider.binding.accept(&mut ui, edit, committed.clone());
    slider.present(&mut ui, frames, STEP, "range drag receipt", preview);
    slider.assert_projection(&ui, preview);
    assert_no_actions(&mut ui);
    observed.range_commits += 1;

    let peer_index = 1 - index;
    let peer = slider.thumbs[peer_index];
    let (cancelled, from) = slider.press(&mut ui, frames, peer, preview);
    assert_ne!(cancelled, edit);
    let value = if peer_index == 0 { 5.0 } else { 95.0 };
    let to = slider.point_at(&ui, value);
    let mut abandoned = preview;
    abandoned[peer_index] = value;
    slider.move_thumb(&mut ui, frames, cancelled, from, to, abandoned);
    slider.assert_projection(&ui, preview);
    assert!(dispatch_device(&mut ui, MOUSE, InputEvent::PointerCancel { id: POINTER }).consumed);
    slider.present(&mut ui, frames, STORM_STEP, "range pointer cancel", preview);
    slider.binding.assert_actions(
        &mut ui,
        cancelled,
        ChangeSource::Mouse,
        &[(EditPhase::Cancel, UiValue::Null)],
    );
    assert_eq!(slider.binding.state(&ui).edit_key(), None);
    assert_eq!(ui.store.get(channels), Some(&committed));
    slider.assert_projection(&ui, preview);
    assert_no_captures(&ui);

    let _ = dispatch_device(&mut ui, MOUSE, PointerPhase::Up(BUTTON).at(POINTER, to));
    slider.present(
        &mut ui,
        frames,
        STORM_STEP,
        "range release after cancel",
        preview,
    );
    assert_no_actions(&mut ui);
    assert_eq!(slider.binding.state(&ui).edit_key(), None);
    slider.assert_projection(&ui, preview);
    observed.range_cancels += 1;
    finish_actor(&mut ui, frames);
}
