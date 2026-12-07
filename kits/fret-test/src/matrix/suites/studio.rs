//! Numeric editor contracts for Studio skins.

use fret_a11y::accesskit::Role;
use fret_base::WriteOutcome;
use fret_core::{EditMode, EditPhase, UiAction};

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError, drivers::ScrubberDriver, harness::require,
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
