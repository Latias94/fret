use fret_core::{ChangeSource, EditMode, SeatId, SurfaceOrigin};
use fret_data::{PathId, UiValue, expr::VectorChannel};
use smol_str::SmolStr;

use crate::ControlId;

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
    pub target: fret_core::NodeId,
    pub surface: SurfaceOrigin,
    pub source: ChangeSource,
    pub value: UiValue,
    pub mode: EditMode,
    pub phase: DraftPhase,
    pub text: Option<SmolStr>,
    pub scrub: Option<Scrub>,
    pub host_target: Option<(PathId, Option<VectorChannel>)>,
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
    pub source: ChangeSource,
    pub expected: UiValue,
    pub submitted_frame: u64,
    pub acknowledged_revision: Option<u64>,
}
