use fret_core::{ChangeSource, EditMode, NodeId, SeatId, SurfaceOrigin, TransactionId, UiTree};
use fret_data::{PathId, UiValue, expr::VectorChannel};
use smol_str::SmolStr;

use crate::{ControlId, ControlState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EditKey {
    pub control: ControlId,
    pub generation: u32,
    pub seat: SeatId,
    pub tx: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRejection {
    pub code: SmolStr,
    pub message: SmolStr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WriteOutcome<T = UiValue> {
    Accepted { canonical: T, revision: u64 },
    Rejected(WriteRejection),
    Conflict { current: T, revision: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum WriteIssue {
    Rejected(WriteRejection),
    Conflict { current: UiValue, revision: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftPhase {
    Editing,
    Settling,
    AwaitingReceipt,
}

#[derive(Debug)]
pub(crate) struct Draft {
    pub key: EditKey,
    pub target: NodeId,
    pub control_identity: u64,
    pub target_identity: u64,
    pub surface: SurfaceOrigin,
    pub source: ChangeSource,
    pub value: UiValue,
    pub mode: EditMode,
    pub phase: DraftPhase,
    pub text: Option<SmolStr>,
    pub scrub: Option<Scrub>,
    pub host_target: Option<(PathId, Option<VectorChannel>)>,
}

impl Draft {
    pub(crate) fn matches_nodes(&self, tree: &UiTree, root: NodeId) -> bool {
        tree.kind(root).is_some()
            && tree.semantics_id(root) == self.control_identity
            && tree.kind(self.target).is_some()
            && tree.semantics_id(self.target) == self.target_identity
    }

    pub(crate) fn set_absolute(&mut self, value: UiValue) {
        self.mode = EditMode::Absolute(value.clone());
        self.value = value;
        self.text = None;
    }

    pub(crate) fn preview(&self) -> Option<&Self> {
        (self.phase != DraftPhase::AwaitingReceipt).then_some(self)
    }

    pub(crate) fn reopen(&mut self) {
        self.key.tx = TransactionId::allocate().0;
        self.phase = DraftPhase::Editing;
        self.host_target = None;
    }
}

impl ControlState {
    pub(crate) fn preview_draft(&self) -> Option<&Draft> {
        self.draft.as_ref().and_then(Draft::preview)
    }

    pub(crate) fn waiting_for_receipt(&self) -> bool {
        matches!(
            self.draft_phase(),
            Some(DraftPhase::Settling | DraftPhase::AwaitingReceipt)
        )
    }
}

#[derive(Debug)]
pub(crate) struct Scrub {
    pub pointer: fret_core::PointerId,
    pub target: fret_core::NodeId,
    pub baseline: f64,
    pub travel: f64,
}

#[derive(Debug)]
pub(crate) struct InFlightWrite {
    pub key: EditKey,
    pub expected: UiValue,
    pub submitted_frame: u64,
    pub acknowledged_revision: Option<u64>,
}

impl InFlightWrite {
    pub(crate) fn advance(&self, draft: &mut Draft, frame: u64) -> bool {
        if self.acknowledged_revision.is_some()
            || draft.key != self.key
            || draft.phase != DraftPhase::Settling
            || frame <= self.submitted_frame
        {
            return false;
        }
        draft.phase = DraftPhase::AwaitingReceipt;
        true
    }
}
