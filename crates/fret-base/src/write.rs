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

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum DraftMode {
    Absolute,
    RelativeDelta(f64),
    ScaleRatio(f64),
}

impl From<&EditMode> for DraftMode {
    fn from(mode: &EditMode) -> Self {
        match mode {
            EditMode::Absolute(_) => Self::Absolute,
            EditMode::RelativeDelta(delta) => Self::RelativeDelta(*delta),
            EditMode::ScaleRatio(ratio) => Self::ScaleRatio(*ratio),
        }
    }
}

impl DraftMode {
    pub(crate) fn with_value(self, value: impl FnOnce() -> UiValue) -> EditMode {
        match self {
            Self::Absolute => EditMode::Absolute(value()),
            Self::RelativeDelta(delta) => EditMode::RelativeDelta(delta),
            Self::ScaleRatio(ratio) => EditMode::ScaleRatio(ratio),
        }
    }

    pub(crate) fn baseline(self, value: impl FnOnce() -> UiValue) -> EditMode {
        match self {
            Self::Absolute => EditMode::Absolute(value()),
            Self::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
            Self::ScaleRatio(_) => EditMode::ScaleRatio(1.0),
        }
    }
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
    pub mode: DraftMode,
    pub phase: DraftPhase,
    pub text: Option<SmolStr>,
    pub scrub: Option<Scrub>,
    pub host_target: Option<(PathId, Option<VectorChannel>)>,
    pub writer: Option<WriterAuthority>,
    pub address_revision: Option<u64>,
    pub readback_path: Option<PathId>,
    pub authored_begin: bool,
    pub submitted_frame: u64,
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
        proposal.writer = self.writer;
        proposal.address_revision = self.address_revision;
        proposal.readback_path = self.readback_path;
        proposal
    }

    pub(crate) fn edit_mode(&self, value: &UiValue) -> EditMode {
        self.mode.with_value(|| value.clone())
    }

    pub(crate) fn begin_mode(&self) -> EditMode {
        self.mode
            .baseline(|| self.session.baseline().cloned().unwrap_or_default())
    }

    pub(crate) fn preview(&self) -> Option<&Self> {
        (self.phase != DraftPhase::AwaitingReceipt).then_some(self)
    }

    pub(crate) fn reopen(&mut self, baseline: UiValue) {
        self.key.tx = TransactionId::allocate().0;
        self.phase = DraftPhase::Editing;
        self.host_target = None;
        self.writer = None;
        self.address_revision = None;
        self.authored_begin = false;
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

impl Draft {
    pub(crate) fn advance(&mut self, frame: u64) -> bool {
        if self.phase != DraftPhase::Settling || frame <= self.submitted_frame {
            return false;
        }
        self.phase = DraftPhase::AwaitingReceipt;
        true
    }
}
