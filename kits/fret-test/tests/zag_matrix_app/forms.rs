use fret_a11y::accesskit::{Invalid, Role};
use fret_base::{ControlEvent, ControlInput, WriteRejection};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerButton,
    PointerId, SeatId, UiAction, Utf16Range,
    input::{ClipboardIntent, PointerPhase},
    observe::SnapshotMode,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::UiValue;
use fret_render::{Color, DrawCmd};
use fret_test::{Finder, FretTester};
use fret_tooling::oracle::{
    FormResetFrame, FormResetReplay, NumberFieldRepeatSample, OracleVerdict,
    inspect_form_initial_reset, inspect_number_field_hold_repeat,
    inspect_number_field_repeat_stopped,
};

use super::{
    Projection, SIZE, accept, advance, center, commit, control, focus, frame, mount, mount_at,
    node, one, part, parts, press, set,
};

const PIN_FORM: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Form } from "@fret_ui/app/components/form.fret"

import { Field } from "@fret_ui/app/components/field.fret"

import { PinInput } from "@fret_ui/app/components/pin_input.fret"

extern code: String

extern required_code: Bool

extern masked: Bool

extern rtl: Bool

action submit_form() = "pin.submit"

action completed(String) = "pin.complete"

export component Main() {
    col(w: 100%, h: 100%, pad: 12px, direction: rtl ? .rtl : .ltr) {
        Form(show_submit: true, label: "Verify") {
            on submit => emit submit_form()
            Field(label: "", required: required_code) {
                PinInput(value <=> code, length: 6, mask: masked) {
                    on complete(code) => emit completed(code)
                }
            }
        }
    }
}
"#;

fn setup(required: bool, masked: bool, rtl: bool) -> [(&'static str, UiValue); 4] {
    [
        ("code", "".into()),
        ("required_code", required.into()),
        ("masked", masked.into()),
        ("rtl", rtl.into()),
    ]
}

const NUMBER_REPEAT: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { NumberField } from "@fret_ui/app/components/field.fret"

state count: Number? = 2

export component Main() {
    NumberField(value <=> count, min: 0, max: 5, step: 1)
}
"#;

#[test]
fn focused_input_high_contrast_selection_and_text_are_both_legible() {
    let mut ui = mount_at(
        r#"@fret(1)

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { Input } from "@fret_ui/app/components/field.fret"

state value: String = "Selected text"

export component Main() {
    frame(w: 100%, h: 100%) @theme(apply: high_contrast) {
        Input(value <=> value)
    }
}
"#,
        &[],
        SIZE,
        |env| env.high_contrast = true,
    );
    let input = one(&ui, Finder::Role(SemanticsRole::TextInput));
    ui.dispatch(InputEvent::WindowFocus(true));
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(input));
    assert!(ui.tree.window_has_focus(ui.root()));
    assert!(ui.tree.set_text_selection_utf16(input, [0, 13]));
    frame(&mut ui);
    assert_eq!(ui.tree.copy_selection(ui.root()), Some("Selected text"));

    let frame = one(&ui, Finder::Key("input_frame"));
    let bg = ui.tree.style(frame).unwrap().background;
    assert_eq!(bg, Color::BLACK);
    let fill = ui.tree.text_style(input).unwrap().selection_color.unwrap();
    let ink = ui.tree.style(input).unwrap().text_color;
    assert!(ui.draw_list().commands().iter().any(|command| {
        matches!(command, DrawCmd::SdfQuad { fill: actual, bounds: mark, .. }
            if *actual == fill && mark.width > 0.0 && mark.height > 0.0)
    }));
    let luminance = |color: Color| color.r * 0.2126 + color.g * 0.7152 + color.b * 0.0722;
    let selected = luminance(fill) * fill.a + luminance(bg) * (1.0 - fill.a);
    let fill_contrast = (selected + 0.05) / (luminance(bg) + 0.05);
    let text_contrast = (luminance(ink) + 0.05) / (selected + 0.05);
    assert!(
        fill_contrast >= 3.0,
        "selection against input: {fill_contrast}:1"
    );
    assert!(
        text_contrast >= 4.5,
        "text against selection: {text_contrast}:1"
    );
}

fn repeat_sample(ui: &FretTester) -> NumberFieldRepeatSample {
    NumberFieldRepeatSample::capture(
        &ui.tree,
        &ui.base,
        ui.root(),
        control(ui, "drag_number").node(),
    )
}

fn hold_increase(ui: &mut FretTester) -> [f32; 2] {
    let point = center(ui, part(ui, "drag_number", "increase"));
    assert!(
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point))
            .consumed
    );
    point
}

#[test]
fn number_field_oracle_observes_repeat_deadlines_and_parks_at_maximum() {
    let mut ui = mount(NUMBER_REPEAT, &[]);
    let start = ui.tree.frame_monotonic_ns();
    let point = hold_increase(&mut ui);
    let samples = [399, 1, 60].map(|delta| {
        advance(&mut ui, delta);
        repeat_sample(&ui)
    });
    let finding = inspect_number_field_hold_repeat(start, [3.0, 4.0, 5.0], samples);
    assert_eq!(
        finding.verdict,
        OracleVerdict::Pass,
        "{finding:?}, {samples:?}"
    );
    let mut leaking = samples;
    leaking[2].captures = 1;
    assert_eq!(
        inspect_number_field_hold_repeat(start, [3.0, 4.0, 5.0], leaking).verdict,
        OracleVerdict::Fail
    );
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
    advance(&mut ui, 400);
    assert_eq!(repeat_sample(&ui).value, samples[2].value);
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn number_field_oracle_observes_release_and_blur_before_repeat() {
    for blur in [false, true] {
        let mut ui = mount(NUMBER_REPEAT, &[]);
        let point = hold_increase(&mut ui);
        advance(&mut ui, 399);
        let before = repeat_sample(&ui);
        let event = if blur {
            InputEvent::WindowFocus(false)
        } else {
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point)
        };
        ui.dispatch(event);
        let stopped = repeat_sample(&ui);
        advance(&mut ui, 61);
        let late = repeat_sample(&ui);
        let finding = inspect_number_field_repeat_stopped(before, stopped, late);
        assert_eq!(
            finding.verdict,
            OracleVerdict::Pass,
            "blur={blur}, {finding:?}"
        );
        assert!(ui.take_output().actions.is_empty());
    }
}

const RESET_FORM: &str = r#"@fret(1)

extern amount: Number

export component Main() {
    form(key: "reset-form") {
        field(key: "amount-field") {
            frame() as part input {
                drag_number(value <=> amount, min: 0, max: 10) {
                    text_input(key: "amount-editor", w: 120px, h: 24px) as part input
                }
            }
        }
        field() {
            frame() as part input {
                pin_input(default_value: "824691", length: 6, mask: true) {
                    text_input(key: "secret-editor", w: 120px, h: 24px) as part input
                }
            }
        }
    }
}
"#;

#[test]
fn form_oracle_checks_initial_reset_late_receipt_idempotence_and_redaction() {
    let mut ui = mount(RESET_FORM, &[("amount", 2.0.into())]);
    let root = ui.root();
    let form_node = node(&ui, "reset-form");
    let field_node = node(&ui, "amount-field");
    let editor = node(&ui, "amount-editor");
    let secret = part(&ui, "pin_input", "input");
    let form = ui.base.control(form_node).unwrap();
    let field = ui.base.control(field_node).unwrap();
    let sample = |ui: &FretTester, actions: &[UiAction]| {
        assert_masked_without_trace(ui, secret, "824691");
        FormResetFrame::capture(
            &ui.tree,
            &[form_node, field_node, editor],
            control(ui, "drag_number").accepted_value().as_f64(),
            actions,
            secret,
        )
    };
    let initial = sample(&ui, &[]);
    let edit = ui
        .base
        .handle(
            &mut ui.tree,
            &mut ui.store,
            root,
            ControlInput {
                target: editor,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Keyboard,
                event: ControlEvent::Commit(7.0.into()),
            },
        )
        .unwrap();
    let edit_action = commit(&mut ui, "amount", 7.0.into());
    let late_outcome = accept(&mut ui, &edit_action, 7.0.into());
    let validation = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    assert!(ui.base.resolve_field_validation(
        &mut ui.tree,
        validation,
        Err(WriteRejection {
            code: "invalid".into(),
            message: "Invalid amount".into(),
        })
    ));
    let edited = sample(&ui, &[]);
    assert_eq!(edited.value, Some(7.0));

    assert!(
        ui.base
            .reset_form_to_initial(&mut ui.tree, &mut ui.store, form)
    );
    let output = ui.take_output().actions;
    let reset_action = output
        .iter()
        .find(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: fret_core::EditPhase::Commit,
                    ..
                }
            )
        })
        .unwrap();
    assert!(matches!(
        reset_action,
        UiAction::SetPath {
            mode: fret_core::EditMode::Absolute(UiValue::F64(2.0)),
            ..
        }
    ));
    accept(&mut ui, reset_action, 2.0.into());
    let reset = sample(&ui, &output);
    assert_eq!(reset.commits, 1);
    let late_receipt_accepted =
        ui.base
            .acknowledge_write(&mut ui.tree, &mut ui.store, edit, late_outcome);
    frame(&mut ui);
    let output = ui.take_output().actions;
    let late_receipt = sample(&ui, &output);
    assert!(
        ui.base
            .reset_form_to_initial(&mut ui.tree, &mut ui.store, form)
    );
    frame(&mut ui);
    let output = ui.take_output().actions;
    let second_reset = sample(&ui, &output);
    assert!(output.is_empty());
    let replay = FormResetReplay {
        initial,
        edited,
        reset,
        late_receipt,
        second_reset,
        late_receipt_accepted,
    };
    assert_eq!(initial.value, Some(2.0));
    let finding = inspect_form_initial_reset(&replay);
    assert_eq!(
        finding.verdict,
        OracleVerdict::Pass,
        "{finding:?}, {replay:?}"
    );
    let broken = FormResetReplay {
        second_reset: FormResetFrame {
            value: Some(7.0),
            commits: 1,
            sensitive_redacted: false,
            ..second_reset
        },
        ..replay
    };
    assert_eq!(
        inspect_form_initial_reset(&broken).verdict,
        OracleVerdict::Fail
    );
}

fn click_submit(ui: &mut FretTester) {
    let submit = part(ui, "form", "trigger");
    let point = center(ui, submit);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    frame(ui);
}

fn paste(ui: &mut FretTester, editor: NodeId, text: &str) {
    let root = ui.root();
    let stroke = KeyStroke::logical(
        KeyCode::Character("v".into()),
        ui.tree.shortcut_platform().primary_modifiers(),
    );
    let event = InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    };
    let snapshot = ui.base.capture_input(&ui.tree, &event);
    assert!(
        ui.base
            .pre_dispatch(
                &mut ui.tree,
                &mut ui.store,
                root,
                &event,
                Default::default(),
                snapshot
            )
            .is_none()
    );
    let mut response = ui.base.dispatch_core_input(
        &mut ui.tree,
        &ui.store,
        root,
        event.clone().into(),
        Default::default(),
    );
    let request = response
        .clipboard
        .take()
        .expect("paste requested from the host");
    assert_eq!(request.intent(), ClipboardIntent::Paste);
    assert_eq!(request.target(), editor);
    assert!(ui.base.apply_clipboard_paste(&mut ui.tree, request, text));
    ui.base.route_host_input(
        &mut ui.tree,
        &mut ui.store,
        root,
        &event,
        snapshot,
        &mut response,
    );
    ui.dispatch(InputEvent::KeyUp { stroke });
    frame(ui);
}

fn expect_event(ui: &mut FretTester, expected: &str, payload: Option<&str>) {
    let output = ui.take_output();
    let [
        UiAction::Trigger {
            action,
            payload: actual,
            ..
        },
    ] = output.actions.as_slice()
    else {
        panic!(
            "expected exactly one {expected} event, got {} actions",
            output.actions.len()
        );
    };
    assert_eq!(ui.store.action_interner().resolve(*action), Some(expected));
    assert!(actual.as_ref().and_then(UiValue::as_str) == payload);
}

fn expect_invalid(ui: &FretTester, editor: NodeId, error_code: &str) {
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(
        ui.tree
            .semantic_flags(editor)
            .contains(SemanticsFlags::INVALID)
    );
    let error = ui
        .tree
        .semantic_node(editor)
        .unwrap()
        .properties
        .unwrap()
        .error_message
        .expect("invalid editor has its error relation");
    assert!(
        ui.tree
            .node_ids()
            .any(|id| ui.tree.state_attr(id, "data-error-code") == Some(error_code))
    );
    let native = Projection::new(ui);
    assert_eq!(native.update.focus, native.id(editor));
    assert_eq!(native.node(editor).invalid(), Some(Invalid::True));
    assert_eq!(native.node(editor).error_message(), Some(native.id(error)));
}

#[test]
fn pin_form_validates_optional_and_required_empty_partial_complete_and_shortened_codes() {
    for required in [false, true] {
        let mut ui = mount(PIN_FORM, &setup(required, false, false));
        let editor = part(&ui, "pin_input", "input");
        click_submit(&mut ui);
        if required {
            assert!(ui.take_output().actions.is_empty());
            expect_invalid(&ui, editor, "valueMissing");
        } else {
            expect_event(&mut ui, "pin.submit", None);
            assert!(
                !ui.tree
                    .semantic_flags(editor)
                    .contains(SemanticsFlags::INVALID)
            );
        }

        focus(&mut ui, editor);
        assert!(ui.dispatch(InputEvent::TextCommit("12".into())).consumed);
        frame(&mut ui);
        let partial = commit(&mut ui, "code", "12".into());
        accept(&mut ui, &partial, "12".into());
        assert!(press(&mut ui, KeyCode::Enter).consumed);
        assert!(ui.take_output().actions.is_empty());
        expect_invalid(&ui, editor, "tooShort");

        paste(&mut ui, editor, "-34-56-");
        let complete = commit(&mut ui, "code", "123456".into());
        accept(&mut ui, &complete, "123456".into());
        expect_event(&mut ui, "pin.complete", Some("123456"));
        assert!(Projection::new(&ui).node(editor).error_message().is_none());
        click_submit(&mut ui);
        expect_event(&mut ui, "pin.submit", None);

        focus(&mut ui, editor);
        press(&mut ui, KeyCode::End);
        press(&mut ui, KeyCode::Backspace);
        let shorter = commit(&mut ui, "code", "12345".into());
        accept(&mut ui, &shorter, "12345".into());
        click_submit(&mut ui);
        assert!(ui.take_output().actions.is_empty());
        expect_invalid(&ui, editor, "tooShort");
    }
}

fn assert_masked_without_trace(ui: &FretTester, editor: NodeId, secret: &str) {
    assert!(
        ui.tree
            .semantic_flags(editor)
            .contains(SemanticsFlags::SECRET)
    );
    assert_eq!(
        ui.tree.text_for_range_utf16(editor, Utf16Range::new(0, 2)),
        None
    );
    let native = Projection::new(ui);
    assert!(native.node(editor).value().is_none());
    assert!(native.update.nodes.iter().all(|(_, node)| {
        [node.label(), node.value()]
            .into_iter()
            .flatten()
            .all(|text| !text.contains(secret))
    }));
    for mode in [SnapshotMode::Public, SnapshotMode::Inspector] {
        assert!(!format!("{:?}", ui.tree.snapshot(mode)).contains(secret));
    }
}

fn assert_masked(ui: &FretTester, editor: NodeId, secret: &str) {
    assert_masked_without_trace(ui, editor, secret);
    let trace = ui.tree.routing_trace().unwrap();
    assert!(!trace.entries().is_empty());
    assert!(!format!("{trace:?}").contains(secret));
}

#[test]
fn masked_pin_rtl_slot_clicks_and_delayed_receipt_keep_the_code_private() {
    const CODE: &str = "864209";
    let mut ui = mount_at(PIN_FORM, &setup(false, true, true), SIZE, |env| {
        *env = env.with_font_scale(2.0);
        env.high_contrast = true;
    });
    ui.tree.enable_routing_trace(true);
    let editor = part(&ui, "pin_input", "input");
    let slots = parts(control(&ui, "pin_input"), "slot").collect::<Vec<_>>();
    assert_eq!(slots.len(), 6);
    let pin = control(&ui, "pin_input").node();
    assert!(ui.tree.resolved_layout_direction(pin).is_rtl());
    assert!(
        slots
            .windows(2)
            .all(|pair| center(&ui, pair[0])[0] < center(&ui, pair[1])[0])
    );

    focus(&mut ui, editor);
    paste(&mut ui, editor, "8-6-4 2-0-9");
    let complete = commit(&mut ui, "code", CODE.into());
    assert!(control(&ui, "pin_input").accepted_value().as_str() == Some(""));
    press(&mut ui, KeyCode::Enter);
    advance(&mut ui, 90);
    assert!(ui.take_output().actions.is_empty());
    assert_masked(&ui, editor, CODE);

    let receipt = accept(&mut ui, &complete, CODE.into());
    expect_event(&mut ui, "pin.complete", Some(CODE));
    assert!(!ui.acknowledge_base_write(&complete, receipt));
    for slot in &slots {
        assert!(
            matches!(ui.tree.text_content(*slot), Some(fret_core::text::TextContent::Plain(text)) if text == "•")
        );
    }
    let first = ui.tree.visual_bounds(slots[0]).unwrap();
    for (slot, point, caret) in [
        (slots[0], [first.x + 1.0, first.y + first.height * 0.5], 0),
        (slots[5], center(&ui, slots[5]), 6),
    ] {
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            ui.dispatch(phase.at(PointerId::Mouse, point));
        }
        frame(&mut ui);
        assert_eq!(ui.tree.focused(), Some(editor));
        assert_eq!(
            ui.tree.selected_range_utf16(editor),
            Some(Utf16Range::new(caret, caret))
        );
        assert_eq!(ui.tree.state_attr(slot, "data-active"), Some("true"));
        assert_masked(&ui, editor, CODE);
    }
    assert_eq!(
        Projection::new(&ui).node(editor).role(),
        Role::PasswordInput
    );
    press(&mut ui, KeyCode::Enter);
    expect_event(&mut ui, "pin.submit", None);
}

#[test]
fn search_clear_preserves_preedit_selection_and_accepts_the_next_ime_update() {
    let mut ui = super::mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { SearchInput } from "@fret_ui/app/components/search_input.fret"

extern query: String

export component Main() {
    SearchInput(query <=> query, w: 260px)
}
"#,
        &[("query", "png".into())],
    );
    let editor = one(&ui, Finder::Role(SemanticsRole::TextInput));
    super::focus(&mut ui, editor);
    let key = KeyStroke::logical(KeyCode::End, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: key.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke: key });
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "🌿葉".into(),
            selection_utf16: Some(fret_core::Utf16Range::new(2, 3)),
        })
        .consumed
    );
    super::frame(&mut ui);
    let marked = ui.tree.marked_range_utf16(editor).unwrap();
    let selection = ui.tree.selected_range_utf16(editor).unwrap();
    let token = ui.tree.capture_ime_commit(editor).unwrap();
    let focus_rev = ui.tree.focus_revision_for_seat(fret_core::SeatId::PRIMARY);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "png🌿葉");
    let clear = Finder::Label("Clear search");
    ui.click(&clear, true).unwrap();
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.focus_revision_for_seat(fret_core::SeatId::PRIMARY),
        focus_rev
    );
    assert_eq!(ui.tree.marked_range_utf16(editor), Some(marked));
    assert_eq!(ui.tree.selected_range_utf16(editor), Some(selection));
    assert_eq!(ui.tree.capture_ime_commit(editor), Some(token));
    assert!(ui.take_output().actions.is_empty());
    assert!(
        ui.tree
            .commit_ime_text(ui.root(), token, "葉", fret_core::ChangeSource::Keyboard,)
    );
    super::frame(&mut ui);
    super::commit(&mut ui, "query", "png葉".into());
    set(&mut ui, "query", "png葉");
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.tree.capture_ime_commit(editor), None);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "png葉");
    ui.click(&clear, true).unwrap();
    super::commit(&mut ui, "query", "".into());
    assert_eq!(ui.tree.focused(), Some(editor));
}

#[test]
fn password_paste_select_copy_and_cut_keep_plaintext_inside_the_editor() {
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { PasswordInput } from "@fret_ui/app/components/password_input.fret"

export component Main() {
    state secret: Secret<String> = ""
    PasswordInput(value <=> secret, w: 280px)
}
"#,
        &[],
    );
    let editor = one(&ui, Finder::Role(SemanticsRole::TextInput));
    focus(&mut ui, editor);
    let secret = "synthetic-42";
    paste(&mut ui, editor, secret);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), secret);
    let primary = ui.tree.shortcut_platform().primary_modifiers();
    for character in ["a", "c", "x"] {
        let stroke = KeyStroke::logical(KeyCode::Character(character.into()), primary);
        let response = ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        ui.dispatch(InputEvent::KeyUp { stroke });
        frame(&mut ui);
        assert!(
            response.clipboard.is_none(),
            "clipboard request on {character}"
        );
        assert!(ui.tree.copy_selection(ui.root()).is_none());
        assert!(ui.take_output().actions.is_empty());
        assert!(!format!("{:?}", ui.snapshot()).contains(secret));
        assert!(!format!("{:?}", ui.draw_list()).contains(secret));
        let native = Projection::new(&ui);
        let field = native.node(editor);
        assert_eq!(field.role(), Role::PasswordInput);
        assert!(!field.value().unwrap_or_default().contains(secret));
    }
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), secret);
}

#[test]
fn official_text_fields_keep_a_logical_selection_through_reverse_drags_and_soft_wrap() {
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Input } from "@fret_ui/app/components/field.fret"

import { TextArea } from "@fret_ui/app/components/text_area.fret"

export component Main() {
    state line: String = "alpha beta gamma"
    state notes: String = "alpha beta gamma\nsecond line\n日本語 中文 العربية English trailing words"
    col(w: 160px, gap: 12px) {
        Input(value <=> line)
        TextArea(value <=> notes, h: 184px)
    }
}
"#,
        &[],
    );
    let input = one(&ui, Finder::Role(SemanticsRole::TextInput));
    let area = one(&ui, Finder::Role(SemanticsRole::MultilineTextInput));
    let caret = |ui: &mut FretTester, editor, index| {
        let mut cache = std::mem::take(ui.text_cache());
        let bounds = ui
            .tree
            .bounds_for_range_utf16(editor, Utf16Range::new(index, index), &mut cache)
            .unwrap();
        *ui.text_cache() = cache;
        [bounds.x + 1.0, bounds.y + bounds.height * 0.5]
    };
    let click_at = |ui: &mut FretTester, point| {
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
        frame(ui);
    };
    let reverse_drag = |ui: &mut FretTester, from: [f32; 2], to: [f32; 2]| {
        let mouse = PointerId::Mouse;
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, from));
        ui.dispatch(PointerPhase::Move([to[0] - from[0], to[1] - from[1]]).at(mouse, to));
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(mouse, to));
        frame(ui);
    };
    focus(&mut ui, input);
    let beta = caret(&mut ui, input, 7);
    let alpha = caret(&mut ui, input, 2);
    click_at(&mut ui, beta);
    reverse_drag(&mut ui, beta, alpha);
    assert_eq!(ui.tree.copy_selection(ui.root()), Some("alpha beta"));

    focus(&mut ui, area);
    let second = caret(&mut ui, area, 19);
    let first = caret(&mut ui, area, 2);
    click_at(&mut ui, second);
    click_at(&mut ui, second);
    reverse_drag(&mut ui, second, first);
    assert_eq!(
        ui.tree.copy_selection(ui.root()),
        Some("alpha beta gamma\nsecond line")
    );

    let draft = ui.tree.text_edit(area).unwrap().draft().to_owned();
    let start = "alpha beta gamma\nsecond line\n".encode_utf16().count();
    assert!(ui.tree.set_text_selection_utf16(area, [start; 2]));
    frame(&mut ui);
    let first_line = caret(&mut ui, area, start);
    let last_line = caret(&mut ui, area, draft.encode_utf16().count());
    assert!(last_line[1] > first_line[1]);
    for direction in [NavDirection::Down, NavDirection::Up] {
        let down = direction == NavDirection::Down;
        let stroke = KeyStroke::logical(
            KeyCode::Arrow(direction),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        assert!(
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
        );
        ui.dispatch(InputEvent::KeyUp { stroke });
        frame(&mut ui);
        let range = ui.tree.selected_range_utf16(area).unwrap();
        assert_eq!(range.start, start);
        if down {
            assert!(range.end > start + "日本語 中文 ".encode_utf16().count());
            assert!(
                ui.tree
                    .copy_selection(ui.root())
                    .unwrap()
                    .starts_with("日本語 中文")
            );
        } else {
            assert_eq!(range.end, start);
        }
    }
    assert_eq!(ui.tree.text_edit(area).unwrap().draft(), draft);
    assert!(ui.take_output().actions.is_empty());
}
