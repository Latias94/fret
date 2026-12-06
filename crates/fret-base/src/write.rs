use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EditSession, NodeId,
    OccupantId, SeatId, SurfaceOrigin, TransactionId, UiTree,
};
use fret_data::{PathId, UiValue, WriterAuthority, expr::VectorChannel};
use smol_str::SmolStr;

use crate::{ControlId, ControlState, controls::drag_number::Scrub};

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
    pub control_occupant: OccupantId,
    pub target_occupant: OccupantId,
    // Range controls can move the active thumb within the same legacy edit.
    pub target_identity: u64,
    pub surface: SurfaceOrigin,
    pub surface_occupant: OccupantId,
    pub source: ChangeSource,
    pub reason: ChangeReason,
    pub value: UiValue,
    pub mode: EditMode,
    pub phase: DraftPhase,
    pub text: Option<SmolStr>,
    pub scrub: Option<Scrub>,
    pub host_target: Option<(PathId, Option<VectorChannel>)>,
    pub writer: Option<WriterAuthority>,
    pub session: EditSession<UiValue, ()>,
}

impl Draft {
    pub(crate) fn matches_nodes(&self, tree: &UiTree, root: NodeId) -> bool {
        self.control_occupant.node == root
            && self.control_occupant.is_live_in(tree)
            && self.surface_occupant.is_live_in(tree)
            && self.origin_occupant(tree).is_some()
    }

    fn origin_occupant(&self, tree: &UiTree) -> Option<OccupantId> {
        if !self.target_occupant.is_live_in(tree) {
            None
        } else if self.target_occupant.node == self.target {
            Some(self.target_occupant)
        } else {
            tree.occupant_id(self.target)
                .filter(|_| tree.semantics_id(self.target) == self.target_identity)
        }
    }

    pub(crate) fn proposal(
        &self,
        tree: &UiTree,
        phase: EditPhase,
        mode: EditMode,
    ) -> CoreEditProposal {
        let mut proposal = CoreEditProposal::new(
            TransactionId(self.key.tx),
            phase,
            mode,
            self.reason,
            self.key.seat,
            self.surface,
        );
        proposal.occupant = self.origin_occupant(tree);
        proposal
    }

    pub(crate) fn set_absolute(&mut self, value: UiValue) {
        self.mode = EditMode::Absolute(value.clone());
        self.value = value;
        self.text = None;
    }

    pub(crate) fn preview(&self) -> Option<&Self> {
        (self.phase != DraftPhase::AwaitingReceipt).then_some(self)
    }

    pub(crate) fn reopen(&mut self, baseline: UiValue) {
        self.key.tx = TransactionId::allocate().0;
        self.phase = DraftPhase::Editing;
        self.host_target = None;
        self.session = EditSession::Idle;
        self.session.begin(TransactionId(self.key.tx), baseline, ());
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
