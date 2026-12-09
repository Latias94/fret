use fret_a11y::accesskit::Action;
use fret_core::{KeyCode, NavDirection, PointerId, input::PointerPhase};

use super::{focus, key, pointer, press, release};
use crate::matrix::{MatrixSession, Modality, Perturbation, StepError, harness::require};

pub(in crate::matrix) struct RangeDriver<'a> {
    pub handle: &'a str,
    pub vertical: bool,
}

impl RangeDriver<'_> {
    pub fn value(&self, session: &MatrixSession<'_>) -> Result<f64, StepError> {
        let handle = session.node(self.handle)?;
        session
            .tester()
            .tree
            .semantic_node(handle)
            .and_then(|node| node.numeric)
            .map(|numeric| numeric.value)
            .ok_or_else(|| {
                StepError::contract(format!("{} has no numeric projection", self.handle))
            })
    }

    pub fn increase(&self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        let rtl = session.tester().tree.root_direction().is_rtl();
        if let Some(pointer) = pointer(session.modality()) {
            let initial = self.value(session)?;
            let origin = press(session, self.handle, pointer)?;
            session.interrupt()?;
            let origin = if session.perturbation() == Perturbation::WindowBlur {
                release(session, self.handle, pointer, origin)?;
                require(self.value(session)? == initial, || {
                    format!("blur committed a press on {}", self.handle)
                })?;
                press(session, self.handle, pointer)?
            } else {
                origin
            };
            let delta = if self.vertical {
                [0.0, 24.0]
            } else if rtl {
                [-24.0, 0.0]
            } else {
                [24.0, 0.0]
            };
            let end = [origin[0] + delta[0], origin[1] + delta[1]];
            session.dispatch(
                "drag range handle",
                PointerPhase::Move(delta).at(pointer, end),
            )?;
            return release(session, self.handle, pointer, end);
        }
        focus(session, self.handle)?;
        session.interrupt()?;
        focus(session, self.handle)?;
        match session.modality() {
            Modality::Keyboard => {
                let direction = if self.vertical {
                    NavDirection::Down
                } else if rtl {
                    NavDirection::Left
                } else {
                    NavDirection::Right
                };
                key(session, KeyCode::Arrow(direction))
            }
            Modality::AccessKit => session.accesskit_action(
                "increment range",
                session.node(self.handle)?,
                Action::Increment,
                None,
            ),
            modality => Err(StepError::contract(format!(
                "unsupported range modality {modality:?}"
            ))),
        }
    }
}

pub(in crate::matrix) fn wheel_down(
    session: &mut MatrixSession<'_>,
    viewport: &str,
) -> Result<(), StepError> {
    let node = session.node(viewport)?;
    let point = session
        .tester()
        .gesture_point_for_node(node, PointerId::Mouse, true)?;
    session.dispatch(
        "wheel down in scroll area",
        PointerPhase::Wheel([0.0, 56.0], Default::default()).at(PointerId::Mouse, point),
    )?;
    Ok(())
}
