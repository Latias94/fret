use super::{activate, activate_focused, focus, pointer, press, release};
use crate::matrix::{MatrixSession, StepError};

/// Drives visible form endpoints such as a submit button or a toggle trigger.
#[derive(Clone, Copy, Debug)]
pub struct FormDriver<'a> {
    pub trigger: &'a str,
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
