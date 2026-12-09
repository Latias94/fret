use fret_a11y::accesskit::{Action, Invalid, Role};
use fret_core::semantics::SemanticsFlags;

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{
        FormDriver, activate,
        form::{HoldPress, enter_text, focus_editor},
        pointer,
    },
    harness::require,
    suites::trigger_count,
};

/// Submits an empty required `form.editor`, then fills it and activates `form.submit` again.
/// The fixture emits `matrix.submit` for a valid submission.
pub fn run_form_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let editor = "form.editor";
    let submit = "form.submit";
    let invalid = |session: &MatrixSession<'_>, expected: bool| -> Result<(), StepError> {
        let node = session.node(editor)?;
        let actual = session
            .tester()
            .tree
            .semantic_flags(node)
            .contains(SemanticsFlags::INVALID);
        require(actual == expected, || {
            format!("form editor invalid={actual}, expected {expected}")
        })?;
        if session.accesskit().is_some() {
            require(
                session.accesskit_node(node).is_some_and(|node| {
                    node.role() == Role::TextInput
                        && node.data().invalid() == expected.then_some(Invalid::True)
                }),
                || "native field validation disagrees with the editor".into(),
            )?;
        }
        Ok(())
    };
    invalid(session, false)?;
    if session.modality() == Modality::AccessKit {
        session.route_accesskit_action(
            "submit empty form",
            session.node(submit)?,
            Action::Click,
            None,
        )?;
    } else {
        activate(session, submit)?;
    }
    require(trigger_count(session, "matrix.submit", None) == 0, || {
        "empty form submitted".into()
    })?;
    invalid(session, true)?;
    session.interrupt()?;
    invalid(session, true)?;
    focus_editor(session, editor)?;
    enter_text(session, editor, "Ada", "Ada")?;
    invalid(session, false)?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(session.node("form.root")?)
                .is_some_and(|node| node.role() == Role::Form),
            || "form has no native Form role".into(),
        )?;
    }
    activate(session, submit)?;
    require(trigger_count(session, "matrix.submit", None) == 1, || {
        "valid form did not submit exactly once".into()
    })
}

/// Filters non-digits from a four-slot `pin.editor` and publishes `matrix.complete` once.
pub fn run_pin_input_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let editor = "pin.editor";
    focus_editor(session, editor)?;
    enter_text(session, editor, "1x", "1x")?;
    let value = |session: &MatrixSession<'_>| {
        let node = session.node(editor)?;
        session
            .tester()
            .tree
            .text_edit(node)
            .map(|editor| editor.draft().to_owned())
            .ok_or_else(|| StepError::contract("PIN editor lost its value"))
    };
    require(value(session)? == "1", || "PIN accepted a non-digit".into())?;
    session.interrupt()?;
    require(value(session)? == "1", || {
        "PIN lost its partial value at the checkpoint".into()
    })?;
    if session
        .tester()
        .tree
        .focused_for_seat(session.modality().seat())
        != Some(session.node(editor)?)
    {
        focus_editor(session, editor)?;
    }
    enter_text(session, editor, "x2345", "1x2345")?;
    require(value(session)? == "1234", || {
        "PIN did not stop at four digits".into()
    })?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(session.node(editor)?)
                .is_some_and(|node| {
                    node.role() == Role::TextInput && node.value().as_deref() == Some("1234")
                }),
            || "PIN editor did not publish the accepted value".into(),
        )?;
    }
    require(
        trigger_count(session, "matrix.complete", Some(&"1234".into())) == 1,
        || "PIN did not emit one completion with the accepted digits".into(),
    )
}

/// Switches two single-selection sections and collapses the selected one again.
/// Maps `accordion.first`, `accordion.second`, `accordion.panel_first`, `accordion.panel_second`.
pub fn run_accordion_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let first = FormDriver {
        trigger: "accordion.first",
    };
    let second = FormDriver {
        trigger: "accordion.second",
    };
    let check = |session: &MatrixSession<'_>, expanded: [bool; 2]| {
        for (trigger, panel, expected) in [
            (first.trigger, "accordion.panel_first", expanded[0]),
            (second.trigger, "accordion.panel_second", expanded[1]),
        ] {
            let node = session.node(trigger)?;
            let panel = session.node(panel)?;
            let tree = &session.tester().tree;
            require(tree.eligibility(panel).is_painted() == expected, || {
                format!("{trigger} panel visibility differed from {expected}")
            })?;
            if session.accesskit().is_some() {
                require(
                    session.accesskit_node(node).is_some_and(|node| {
                        node.role() == Role::Button
                            && node.data().is_expanded() == Some(expected)
                            && (!expected
                                || session.accesskit_node(panel).is_some_and(|panel| {
                                    node.data().controls() == [panel.locate().0]
                                }))
                    }),
                    || format!("{trigger} did not expose expanded={expected} and its live panel"),
                )?;
            }
        }
        Ok(())
    };
    check(session, [false, false])?;
    first.activate_with_interrupt(session)?;
    if session.perturbation() == Perturbation::WindowBlur && pointer(session.modality()).is_some() {
        check(session, [false, false])?;
        first.activate(session)?;
    }
    check(session, [true, false])?;
    second.activate(session)?;
    check(session, [false, true])?;
    second.activate(session)?;
    check(session, [false, false])
}

/// Arms a 64 ms `hold.trigger`, checking early release, cancellation, and exactly one `matrix.held`.
/// Run with 16 ms single-frame steps so the checkpoint occurs during the hold.
pub fn run_hold_button_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let trigger = "hold.trigger";
    let held = |session: &MatrixSession<'_>| trigger_count(session, "matrix.held", None);
    if session.modality() != Modality::AccessKit {
        HoldPress::begin(session, trigger)?.release(session, trigger)?;
        require(held(session) == 0, || "hold fired on early release".into())?;
    }
    let mut hold = HoldPress::begin(session, trigger)?;
    require(held(session) == 0, || {
        "hold fired before reaching the threshold".into()
    })?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        hold.release(session, trigger)?;
        wait_for_hold(session)?;
        require(held(session) == 0, || {
            "window blur did not cancel the hold".into()
        })?;
        hold = HoldPress::begin(session, trigger)?;
    }
    wait_for_hold(session)?;
    if session.modality() == Modality::AccessKit {
        require(held(session) == 0, || {
            "native hold fired before confirmation".into()
        })?;
        activate(session, trigger)?;
    }
    hold.release(session, trigger)?;
    wait_for_hold(session)?;
    require(held(session) == 1, || {
        format!("hold emitted {} activations, expected one", held(session))
    })
}

fn wait_for_hold(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    for _ in 0..5 {
        session.step_and_audit("advance held button", |_| Ok(()))?;
    }
    Ok(())
}
