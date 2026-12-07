use fret_core::NodeId;

use super::activate;
use crate::matrix::{MatrixSession, StepError};

/// Opens and closes an overlay using its input endpoints.
#[derive(Clone, Copy, Debug)]
pub struct OverlayDriver<'a> {
    pub trigger: &'a str,
    pub panel: &'a str,
    pub close: &'a str,
}

impl OverlayDriver<'_> {
    pub fn open(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        activate(session, self.trigger)
    }

    pub fn dismiss(self, session: &mut MatrixSession<'_>) -> Result<(), StepError> {
        activate(session, self.close)
    }

    pub fn presented_panel(self, session: &MatrixSession<'_>) -> Result<Option<NodeId>, StepError> {
        Ok(session
            .find(self.panel)?
            .filter(|&panel| session.tester().tree.layers().contains(panel)))
    }
}
