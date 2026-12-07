use fret_core::{NavDirection, NodeId, SeatId};

use super::{confirm, navigate};
use crate::matrix::{MatrixSession, Modality, StepError};

/// Sends input to either seat using the same gamepad routing as a single-seat session.
#[derive(Clone, Copy, Debug)]
pub struct MultiSeatDriver {
    pub primary: SeatId,
    pub secondary: SeatId,
}

impl MultiSeatDriver {
    pub fn for_session(session: &MatrixSession<'_>) -> Result<Self, StepError> {
        if let Modality::MultiSeat { primary, secondary } = session.modality() {
            Ok(Self { primary, secondary })
        } else {
            Err(StepError::contract(
                "seat focus contract requires MultiSeat input",
            ))
        }
    }

    pub fn navigate(
        self,
        session: &mut MatrixSession<'_>,
        seat: SeatId,
        direction: NavDirection,
    ) -> Result<(), StepError> {
        navigate(session, seat, direction)
    }

    pub fn confirm(self, session: &mut MatrixSession<'_>, seat: SeatId) -> Result<(), StepError> {
        confirm(session, seat)
    }

    pub fn focus(self, session: &MatrixSession<'_>) -> [Option<NodeId>; 2] {
        [self.primary, self.secondary].map(|seat| session.tester().tree.focused_for_seat(seat))
    }
}
