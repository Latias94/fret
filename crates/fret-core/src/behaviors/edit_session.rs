//! Hostless values, edit lifecycles, and transaction delivery contracts.

use crate::{
    ChangeReason, ChangeSource, EditMode, EditPhase, OccupantId, PathId, SeatId, SurfaceOrigin,
    TransactionId, value::VectorChannel,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ControlledValue<V> {
    pub accepted: V,
    pub revision: u64,
    pub source: ChangeSource,
    pub draft: Option<V>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum EditSession<Baseline, Draft> {
    #[default]
    Idle,
    Active {
        tx: TransactionId,
        baseline: Baseline,
        draft: Draft,
        phase: EditPhase,
    },
}

/// The port or data location addressed by a proposal before host target resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditAddress {
    Port {
        owner: OccupantId,
        port: &'static str,
    },
    /// A path in the resolving store, optionally addressing one component of its value.
    Path {
        path: PathId,
        channel: Option<VectorChannel>,
    },
}

/// Phase and origin shared by proposals from headless controllers and editors.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreEditProposal {
    pub tx: TransactionId,
    pub phase: EditPhase,
    pub mode: EditMode,
    pub reason: ChangeReason,
    pub seat: SeatId,
    pub surface: SurfaceOrigin,
    pub occupant: Option<OccupantId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionTargetStatus {
    Accepted,
    Rejected,
    Conflict,
}

/// Settles a host-owned batch after the runtime releases its publication guard.
pub trait TransactionSink<Batch> {
    type Receipt;
    type Rejection;

    /// Applies the batch atomically and returns the host's canonical receipt.
    fn apply(&mut self, batch: Batch) -> Result<Self::Receipt, Self::Rejection>;
}
