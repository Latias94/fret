use fret_a11y::accesskit::{Action, ActionData};
use fret_core::{InputEvent, KeyCode, KeyStroke};

use super::{activate, activate_focused, focus, pointer, press, release};
use crate::matrix::{MatrixSession, StepError};
use crate::matrix::{Modality, harness::require};

/// Drives visible form endpoints such as a submit button or a toggle trigger.
#[derive(Clone, Copy, Debug)]
pub struct FormDriver<'a> {
    pub trigger: &'a str,
}

pub(in crate::matrix) fn focus_editor(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
) -> Result<(), StepError> {
    if pointer(session.modality()).is_some() {
        activate(session, endpoint)
    } else {
        focus(session, endpoint)
    }
}

/// Native editors take a replacement value, while routed text input inserts at the caret.
pub(in crate::matrix) fn enter_text(
    session: &mut MatrixSession<'_>,
    endpoint: &str,
    insert: &str,
    replacement: &str,
) -> Result<(), StepError> {
    if session.modality() == Modality::AccessKit {
        session.accesskit_action(
            "set editor value",
            session.node(endpoint)?,
            Action::SetValue,
            Some(ActionData::Value(replacement.into())),
        )
    } else {
        require(
            session
                .dispatch("commit text", InputEvent::TextCommit(insert.into()))?
                .consumed,
            || format!("text input did not reach {endpoint}"),
        )
    }
}

pub(in crate::matrix) enum HoldPress {
    Pointer(fret_core::PointerId, [f32; 2]),
    Key(KeyStroke),
    AccessKit,
}

impl HoldPress {
    pub fn begin(session: &mut MatrixSession<'_>, endpoint: &str) -> Result<Self, StepError> {
        if let Some(pointer) = pointer(session.modality()) {
            return Ok(Self::Pointer(pointer, press(session, endpoint, pointer)?));
        }
        focus(session, endpoint)?;
        if session.modality() == Modality::AccessKit {
            activate_focused(session, endpoint)?;
            return Ok(Self::AccessKit);
        }
        let stroke = KeyStroke::logical(KeyCode::Space, Default::default());
        session.dispatch(
            "start keyboard hold",
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
        )?;
        Ok(Self::Key(stroke))
    }

    pub fn release(self, session: &mut MatrixSession<'_>, endpoint: &str) -> Result<(), StepError> {
        match self {
            Self::Pointer(pointer, point) => release(session, endpoint, pointer, point),
            Self::Key(stroke) => {
                session.dispatch("release hold key", InputEvent::KeyUp { stroke })?;
                Ok(())
            }
            Self::AccessKit => Ok(()),
        }
    }
}

impl FormDriver<'_> {
    pub fn activate(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        activate(session, self.trigger)
    }

    /// Applies a disruption between press and release, or between focus and activation.
    /// A window blur cancels the pointer press, so the caller can verify it and retry.
    pub fn activate_with_interrupt(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        if let Some(pointer) = pointer(session.modality()) {
            let point = press(session, self.trigger, pointer)?;
            session.interrupt()?;
            release(session, self.trigger, pointer, point)
        } else {
            focus(session, self.trigger)?;
            session.interrupt()?;
            focus(session, self.trigger)?;
            activate_focused(session, self.trigger)
        }
    }

    pub fn pressed(self, session: &MatrixSession<'_>) -> Result<bool, StepError> {
        let node = session.node(self.trigger)?;
        session
            .tester()
            .tree
            .semantic_node(node)
            .and_then(|node| node.pressed)
            .ok_or_else(|| StepError::contract(format!("{:?} has no pressed state", self.trigger)))
    }
}
