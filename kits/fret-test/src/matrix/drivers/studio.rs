use fret_a11y::accesskit::Action;
use fret_core::{KeyCode, NavDirection, input::PointerPhase};

use super::{focus, key, navigate, pointer, press, release};
use crate::matrix::{MatrixSession, Modality, StepError};

/// Adjusts a DragNumber through its scrub handle or numeric editor.
#[derive(Clone, Copy, Debug)]
pub struct ScrubberDriver<'a> {
    pub handle: &'a str,
    pub input: &'a str,
}

impl ScrubberDriver<'_> {
    pub fn value(self, session: &MatrixSession<'_>) -> Result<f64, StepError> {
        let node = session.node(self.input)?;
        session
            .tester()
            .tree
            .semantic_node(node)
            .and_then(|node| node.numeric)
            .map(|numeric| numeric.value)
            .ok_or_else(|| {
                StepError::contract(format!("{:?} has no numeric semantics", self.input))
            })
    }

    pub fn increase(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        self.adjust(session, false)
    }

    /// Interrupts a captured scrub or the focused numeric editor before completing the adjustment.
    pub fn increase_with_interrupt(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        self.adjust(session, true)
    }

    fn adjust(self, session: &mut MatrixSession<'_>, interrupt: bool) -> Result<(), StepError> {
        let modality = session.modality();
        if let Some(pointer) = pointer(modality) {
            let start = press(session, self.handle, pointer)?;
            let slop = session.tester().tree.gesture_slop(pointer);
            // The first move crosses slop. The second actually adjusts the value.
            let distance = slop + 12.0;
            let edge = [start[0] + distance, start[1]];
            let end = [edge[0] + 12.0, edge[1]];
            session.dispatch(
                "cross scrub slop",
                PointerPhase::Move([distance, 0.0]).at(pointer, edge),
            )?;
            session.dispatch(
                "scrub value",
                PointerPhase::Move([12.0, 0.0]).at(pointer, end),
            )?;
            if interrupt {
                session.interrupt()?;
            }
            return release(session, self.handle, pointer, end);
        }
        focus(session, self.input)?;
        if interrupt {
            session.interrupt()?;
            focus(session, self.input)?;
        }
        match modality {
            Modality::AccessKit => session.accesskit_action(
                "increase numeric value",
                session.node(self.input)?,
                Action::Increment,
                None,
            ),
            Modality::Keyboard => key(session, KeyCode::Arrow(NavDirection::Up)),
            _ => navigate(session, modality.seat(), NavDirection::Up),
        }
    }
}

/// Drives tree view focus and item selection across pointer, keyboard, gamepad, and AccessKit.
#[derive(Clone, Copy, Debug)]
pub struct TreeViewDriver<'a> {
    pub root: &'a str,
}

impl TreeViewDriver<'_> {
    pub fn enter(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        if matches!(
            session.modality(),
            Modality::Mouse | Modality::Touch | Modality::AccessKit
        ) {
            Ok(())
        } else {
            focus(session, self.root)
        }
    }

    pub fn select(self, session: &mut MatrixSession<'_>, row: &str) -> Result<(), StepError> {
        super::choose_item(session, row)
    }
}
