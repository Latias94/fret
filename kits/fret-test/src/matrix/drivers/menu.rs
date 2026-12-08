use fret_core::{
    ActiveInputDevice, InputEvent, KeyCode, PointerButton, PointerId, input::PointerPhase,
};

use super::{activate, choose_item, key, pointer, release};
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
            Modality::Mouse | Modality::Touch => {
                // While a menu popup is open its dismiss layer occludes the trigger, so resolve
                // the trigger center without requiring an unobstructed hit on the trigger itself.
                let target = session.node(self.trigger)?;
                let pointer = pointer(session.modality()).expect("pointer modality");
                let point = session
                    .tester()
                    .gesture_point_for_node(target, pointer, false)?;
                if pointer == PointerId::Mouse {
                    session.dispatch(
                        &format!("hover {}", self.trigger),
                        PointerPhase::Move([0.0; 2]).at(pointer, point),
                    )?;
                }
                session.dispatch(
                    &format!("press {}", self.trigger),
                    PointerPhase::Down(PointerButton::Primary).at(pointer, point),
                )?;
                release(session, self.trigger, pointer, point)
            }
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
