use fret_a11y::accesskit::{Invalid, Role};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, PointerButton, PointerId, UiAction,
    Utf16Range,
    input::{ClipboardIntent, PointerPhase},
    observe::SnapshotMode,
    semantics::SemanticsFlags,
};
use fret_data::UiValue;
use fret_test::FretTester;

use super::{
    Projection, SIZE, accept, advance, center, commit, control, focus, frame, mount, mount_at,
    node, part, parts, press,
};

const PIN_FORM: &str = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import { Form } from "@fret-ui/app/components/form.fret"
import { Field } from "@fret-ui/app/components/field.fret"
import { PinInput } from "@fret-ui/app/components/pin_input.fret"
extern code: String
extern required_code: Bool
extern masked: Bool
extern rtl: Bool
action submit_form() = "pin.submit"
action completed(String) = "pin.complete"
export template Main {
    col { width: 100%; height: 100%; padding: 12px; direction: rtl ? "rtl" : "ltr"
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
        let editor = node(&ui, "pin_editor");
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

fn assert_masked(ui: &FretTester, editor: NodeId, secret: &str) {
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
    let pin = node(&ui, "pin");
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
        assert!(matches!(ui.tree.kind(*slot), Some(NodeKind::Text(text)) if text == "•"));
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
