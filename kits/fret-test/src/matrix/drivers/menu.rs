use fret_core::{ActiveInputDevice, InputEvent, KeyCode};

use super::{activate, choose_item, key};
use crate::matrix::{MatrixSession, Modality, StepError};

/// Drives a menu trigger and its roving entries.
#[derive(Clone, Copy, Debug)]
pub struct MenuDriver<'a> {
    pub trigger: &'a str,
}

impl MenuDriver<'_> {
    pub fn open(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        activate(session, self.trigger)
    }

    pub fn choose(self, session: &mut MatrixSession<'_>, entry: &str) -> Result<(), StepError> {
        choose_item(session, entry)
    }

    /// Uses the trigger to dismiss pointer and AccessKit menus, and cancel for navigation devices.
    pub fn dismiss(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        match session.modality() {
            Modality::Mouse | Modality::Touch => activate(session, self.trigger),
            Modality::AccessKit => session.accesskit_action(
                &format!("dismiss {}", self.trigger),
                session.node(self.trigger)?,
                fret_a11y::accesskit::Action::Click,
                None,
            ),
            Modality::Keyboard => key(session, KeyCode::Escape),
            modality => {
                session.dispatch(
                    "cancel menu",
                    InputEvent::Cancel {
                        device: ActiveInputDevice::Gamepad,
                        seat: modality.seat(),
                    },
                )?;
                Ok(())
            }
        }
    }
}
