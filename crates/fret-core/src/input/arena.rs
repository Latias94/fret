//! Ownership and handoff for physical gesture sequences.

use super::{DragEffect, DragKindId, InputDeviceId, PhysicalSequenceId, PointerId};
use crate::{NodeId, OccupantEpoch, OccupantId};

/// An arena-issued generation for one routed gesture sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GestureId(pub u64);

/// A candidate slot within a gesture sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArenaCandidateId(pub u32);

/// Stamps one registration in the owning tree's gesture arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OwnerStamp {
    pub node: NodeId,
    pub occupant: OccupantEpoch,
    pub registration_gen: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragAxis {
    Horizontal,
    Vertical,
    Both,
}

/// Participation rules for one gesture candidate. Slop is in surface-local logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureSpec {
    Tap,
    AxisDrag { axis: DragAxis, slop: f32 },
    FreeDrag { slop: f32 },
    Hold { min_duration_ms: u64 },
    PressDragPick { slop: f32 },
    ScrollPan { horizontal: bool, vertical: bool },
    TransferDrag { kind: DragKindId, slop: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateState {
    Pending,
    Rejected,
    Claimed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequencePhase {
    Collecting,
    Pending,
    Won,
    Ended,
    Cancelled,
}

/// Source identity retained by the host while a winning transfer drag crosses surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferDragHandoff {
    pub device: InputDeviceId,
    pub pointer: PointerId,
    pub sequence: PhysicalSequenceId,
    pub source: OccupantId,
    pub kind: DragKindId,
    pub effect: DragEffect,
}

/// Per-tree owner of gesture sequences and candidate arbitration.
#[derive(Debug, Default)]
pub struct GestureArena {
    _private: (),
}
