use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EditSession, NodeId,
    OccupantId, SeatId, SeatStamp, SurfaceOrigin, TransactionId, UiTree,
};
use fret_data::{PathId, UiValue, WriterAuthority, expr::VectorChannel};
use smol_str::SmolStr;

use crate::{ControlId, ControlState, controls::drag_number::Scrub};

/// Identifies an edit across its preview, commit, and host receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EditKey {
    /// Control that opened the edit.
    pub control: ControlId,
    /// Generation of the control's binding when the edit began.
    pub generation: u32,
    /// Input seat that owns the edit.
    pub seat: SeatId,
    /// Transaction identifier assigned when the edit began.
    pub tx: u64,
}

/// Structured failure to accept a proposed value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteRejection {
    /// Machine-readable reason for the rejection.
    pub code: SmolStr,
    /// Human-readable message suitable for validation feedback.
    pub message: SmolStr,
}

/// Receipt returned by the writer for a submitted edit.
///
/// Deliver it with the original [`EditKey`] so the controller can reject stale
/// receipts after a rebind, cancellation, or subsequent edit.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteOutcome<T = UiValue> {
    /// The writer accepted the change.
    Accepted {
        /// Committed value in the writer's domain, including any normalization.
        canonical: T,
        /// Revision assigned to the committed value.
        revision: u64,
    },
    /// The writer declined the proposal and provides a reason.
    Rejected(WriteRejection),
    /// The edit conflicted with a newer value at the writer.
    Conflict {
        /// Current authoritative value at the writer.
        current: T,
        /// Revision of that authoritative value.
        revision: u64,
    },
}

/// Rejection or conflict retained for a control's feedback and recovery.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteIssue {
    /// The writer declined the edit or the controller rejected the proposal.
    Rejected(WriteRejection),
    /// An authoritative update conflicted with the edit.
    Conflict {
        /// Authoritative value observed when the conflict was recorded.
        current: UiValue,
        /// Revision of that value.
        revision: u64,
    },
}

/// Progress of a live value edit or its pending receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftPhase {
    /// The user can update or submit the draft.
    Editing,
    /// Commit was submitted this frame and the preview may still be displayed.
    Settling,
    /// The preview has retired while the transaction still awaits settlement.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditIntent {
    Interaction,
    FormReset,
}

#[derive(Debug)]
pub(crate) struct Draft {
    pub key: EditKey,
    pub seat_stamp: SeatStamp,
    pub target: NodeId,
    pub control_occupant: OccupantId,
    pub target_occupant: OccupantId,
    // Range controls can move the active thumb within the same legacy edit.
    pub target_identity: u64,
    pub surface: SurfaceOrigin,
    pub surface_occupant: OccupantId,
    pub source: ChangeSource,
    pub reason: ChangeReason,
    pub intent: EditIntent,
    pub mode: DraftMode,
    pub phase: DraftPhase,
    pub text: Option<SmolStr>,
    pub scrub: Option<Scrub>,
    pub host_target: Option<(PathId, Option<VectorChannel>)>,
    pub writer: Option<WriterAuthority>,
    pub address_revision: Option<u64>,
    pub readback_prop: Option<&'static str>,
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
            && tree.is_seat_stamp_live(self.seat_stamp)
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
        proposal.readback_prop = self.readback_prop;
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
