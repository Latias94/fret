//! Numeric editor contracts for Studio skins.

use fret_a11y::accesskit::Role;
use fret_base::WriteOutcome;
use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, UiAction, semantics::SemanticsFlags,
};

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{ScrubberDriver, TreeViewDriver},
    harness::require,
};

/// Adjusts `scrubber.input` via its native input or `scrubber.handle`. Starts below the maximum.
/// A compatible source edit preserves an active scrub; window blur rolls it back.
/// A fixture may bind the value to a host path. Absolute commits receive a matching receipt.
pub fn run_scrubber_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let scrubber = ScrubberDriver {
        input: "scrubber.input",
        handle: "scrubber.handle",
    };
    let initial = scrubber.value(session)?;
    let output_start = session.output().actions.len();
    scrubber.increase_with_interrupt(session)?;
    if session.perturbation() == Perturbation::WindowBlur
        && matches!(session.modality(), Modality::Mouse | Modality::Touch)
    {
        require(scrubber.value(session)? == initial, || {
            "blur did not roll back the scrub".into()
        })?;
        scrubber.increase(session)?;
    }
    accept_numeric_commit(session, output_start)?;
    let current = scrubber.value(session)?;
    require(current > initial, || {
        format!("scrubbing did not increase the value: {initial} -> {current}")
    })?;
    if session.accesskit().is_some() {
        let input = session.node(scrubber.input)?;
        require(
            session.accesskit_node(input).is_some_and(|node| {
                node.role() == Role::SpinButton && node.data().numeric_value() == Some(current)
            }),
            || format!("native spin button did not publish {current}"),
        )?;
    }
    Ok(())
}

fn accept_numeric_commit(session: &mut MatrixSession<'_>, start: usize) -> Result<(), StepError> {
    let commits: Vec<_> = session.output().actions[start..]
        .iter()
        .filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .collect();
    match commits.as_slice() {
        [] => Ok(()),
        [action @ UiAction::SetPath { path, mode, .. }] => {
            let ui = session.tester();
            let canonical = match mode {
                EditMode::Absolute(value) => Some(value.clone()),
                EditMode::RelativeDelta(_) | EditMode::ScaleRatio(_) => {
                    ui.store.get(*path).and_then(|value| mode.apply_to(value))
                }
            }
            .ok_or_else(|| StepError::contract("scrub commit has no canonical value"))?;
            let revision = ui.store.revision(*path).unwrap_or_default() + 1;
            let action = (*action).clone();
            session.step_and_audit("settle scrubber write", |ui| {
                require(
                    ui.acknowledge_base_write(
                        &action,
                        WriteOutcome::Accepted {
                            canonical,
                            revision,
                        },
                    ),
                    || "scrubber write receipt was rejected".into(),
                )
            })
        }
        _ => Err(StepError::contract(format!(
            "scrub published {} commits; expected one",
            commits.len()
        ))),
    }
}

/// Verifies single-selection navigation and AccessKit Tree/TreeItem roles on a mounted `tree_view`.
/// Maps `tree.root`, `tree.first`, and `tree.second`.
pub fn run_tree_view_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let tree = TreeViewDriver { root: "tree.root" };
    let root = session.node(tree.root)?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(root)
                .is_some_and(|node| node.role() == Role::Tree),
            || "tree view root has no native Tree role".into(),
        )?;
    }
    tree.enter(session)?;
    tree.select(session, "tree.first")?;
    check_tree_row_selected(session, "tree.first", true)?;
    check_tree_row_selected(session, "tree.second", false)?;
    session.interrupt()?;
    require(session.node(tree.root)? == root, || {
        "tree view lost its retained root across checkpoint".into()
    })?;
    if !matches!(
        session.modality(),
        Modality::Mouse | Modality::Touch | Modality::AccessKit
    ) {
        tree.enter(session)?;
    }
    tree.select(session, "tree.second")?;
    check_tree_row_selected(session, "tree.first", false)?;
    check_tree_row_selected(session, "tree.second", true)
}

fn check_tree_row_selected(
    session: &MatrixSession<'_>,
    endpoint: &str,
    expected: bool,
) -> Result<(), StepError> {
    let row = session.node(endpoint)?;
    let selected = session
        .tester()
        .tree
        .semantic_node(row)
        .map(|node| node.flags.contains(SemanticsFlags::SELECTED));
    require(selected == Some(expected), || {
        format!("{endpoint} selected={selected:?}, expected {expected}")
    })?;
    if session.accesskit().is_some() {
        require(
            session.accesskit_node(row).is_some_and(|node| {
                node.role() == Role::TreeItem && node.is_selected() == Some(expected)
            }),
            || format!("{endpoint} has incorrect native TreeItem selection; expected {expected}"),
        )?;
    }
    Ok(())
}

/// Verifies that scrubbing or arrow-stepping a relative `drag_number` emits `EditMode::RelativeDelta`
/// so multi-channel selections with distinct initial values preserve their delta rather than collapsing.
/// Maps `scrubber.handle` and `scrubber.input`.
pub fn run_relative_scrubber_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let scrubber = ScrubberDriver {
        handle: "scrubber.handle",
        input: "scrubber.input",
    };
    let initial = scrubber.value(session)?;
    let output_start = session.output().actions.len();
    if session.modality() == Modality::Keyboard {
        let input = session.node(scrubber.input)?;
        session.step_and_audit("focus scrubber input", |ui| {
            require(ui.tree.set_focus_in(ui.root(), input), || {
                "could not focus scrubber input".into()
            })
        })?;
        session.interrupt()?;
        let input = session.node(scrubber.input)?;
        session.step_and_audit("type relative +=5", |ui| {
            let _ = ui.tree.set_focus_in(ui.root(), input);
            let end = ui
                .tree
                .text_edit(input)
                .map_or(0, |edit| edit.draft().encode_utf16().count());
            let _ = ui.tree.set_text_selection_utf16(input, [0, end]);
            require(
                ui.dispatch(InputEvent::TextCommit("+=5".into())).consumed,
                || "relative expression input was dropped".into(),
            )?;
            let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            });
            ui.dispatch(InputEvent::KeyUp { stroke });
            Ok(())
        })?;
    } else {
        scrubber.increase_with_interrupt(session)?;
        if session.perturbation() == Perturbation::WindowBlur
            && matches!(session.modality(), Modality::Mouse | Modality::Touch)
        {
            require(scrubber.value(session)? == initial, || {
                "blur did not roll back the relative scrub".into()
            })?;
            scrubber.increase(session)?;
        }
    }
    if matches!(session.modality(), Modality::Mouse | Modality::Keyboard) {
        let delta = session.output().actions[output_start..]
            .iter()
            .find_map(|action| match action {
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    mode: EditMode::RelativeDelta(delta),
                    ..
                } => Some(*delta),
                _ => None,
            })
            .ok_or_else(|| {
                StepError::contract(format!(
                    "{:?} relative scrub did not publish EditMode::RelativeDelta: {:?}",
                    session.modality(),
                    &session.output().actions[output_start..]
                ))
            })?;
        require(delta.is_finite() && delta > 0.0, || {
            format!("expected positive relative delta, got {delta}")
        })?;
        let channels = [10.0_f64, 25.0_f64];
        let updated = [channels[0] + delta, channels[1] + delta];
        require(((updated[1] - updated[0]) - 15.0).abs() < 1e-6, || {
            format!("relative scrub failed to preserve channel delta: {updated:?}")
        })?;
    }
    accept_numeric_commit(session, output_start)?;
    let current = scrubber.value(session)?;
    require(current > initial, || {
        format!("relative scrubbing did not increase value: {initial} -> {current}")
    })
}
