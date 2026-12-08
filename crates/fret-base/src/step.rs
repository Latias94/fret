use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, NodeId, SeatId, input::PointerCapture,
};
use fret_data::UiValue;
use smallvec::SmallVec;

/// The routed origin shared by the phases of an edit.
#[derive(Debug, Clone, Copy)]
pub struct EditOrigin {
    pub target: NodeId,
    pub surface: NodeId,
    pub seat: SeatId,
    pub source: ChangeSource,
}

/// A transition's proposed edit, before the driver resolves its write route.
#[derive(Debug, Clone, PartialEq)]
pub struct EditProposal {
    pub(crate) value: UiValue,
    mode: EditMode,
    pub phase: EditPhase,
    pub reason: ChangeReason,
}

impl EditProposal {
    pub fn relative(
        value: UiValue,
        delta: f64,
        phase: EditPhase,
        reason: ChangeReason,
    ) -> Option<Self> {
        Self::numeric(value, delta, EditMode::RelativeDelta, phase, reason)
    }

    /// Proposes a cumulative multiplier of the value at Begin.
    pub fn scale_ratio(
        value: UiValue,
        ratio: f64,
        phase: EditPhase,
        reason: ChangeReason,
    ) -> Option<Self> {
        Self::numeric(value, ratio, EditMode::ScaleRatio, phase, reason)
    }

    fn numeric(
        value: UiValue,
        operand: f64,
        mode: fn(f64) -> EditMode,
        phase: EditPhase,
        reason: ChangeReason,
    ) -> Option<Self> {
        (operand.is_finite()
            && (value.as_f64().is_some_and(f64::is_finite)
                || value.as_i64().is_some()
                || value.as_u64().is_some()))
        .then_some(Self {
            value,
            mode: mode(operand),
            phase,
            reason,
        })
    }

    pub fn value(&self) -> &UiValue {
        &self.value
    }

    pub fn mode(&self) -> &EditMode {
        &self.mode
    }

    pub fn absolute(value: UiValue, phase: EditPhase, reason: ChangeReason) -> Self {
        Self {
            mode: EditMode::Absolute(value.clone()),
            value,
            phase,
            reason,
        }
    }
}

/// Facts a transition can read without borrowing the tree or the data store.
#[derive(Debug, Clone, Copy)]
pub struct ControlReadView<'a> {
    pub accepted: &'a UiValue,
    pub displayed: &'a UiValue,
    pub writable: bool,
}

#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum EffectOp {
    Capture(PointerCapture),
    Release(PointerCapture),
    Focus(NodeId),
}

/// Data produced by a controller and applied by its runtime.
#[derive(Debug, Default)]
pub struct StepOutput<Changes = ()> {
    pub changes: Changes,
    pub effects: SmallVec<[EffectOp; 2]>,
    pub proposal: Option<EditProposal>,
}
