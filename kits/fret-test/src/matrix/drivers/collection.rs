use super::{activate, choose_item, focus};
use crate::matrix::{MatrixSession, Modality, StepError};

/// Drives a select popup or an inline listbox with the same option selection operations.
#[derive(Clone, Copy, Debug)]
pub struct CollectionDriver<'a> {
    pub list: &'a str,
    pub trigger: Option<&'a str>,
}

impl CollectionDriver<'_> {
    pub fn enter(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        if let Some(trigger) = self.trigger {
            activate(session, trigger)
        } else if matches!(session.modality(), Modality::Mouse | Modality::Touch) {
            Ok(())
        } else {
            focus(session, self.list)
        }
    }

    pub fn choose(self, session: &mut MatrixSession<'_>, option: &str) -> Result<(), StepError> {
        choose_item(session, option)
    }
}
