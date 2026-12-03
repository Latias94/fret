//! Hostless canvas painting, navigation, and editor models.

#![forbid(unsafe_code)]

pub mod curve;
pub mod gradient;
pub mod painter;
pub mod panner;

pub use curve::{
    BezierCurve, CurveKey, CurveKeyId, CurveSnapshot, CurveTransaction, TangentMode, TangentSide,
};
pub use gradient::{
    GradientInterpolation, GradientRamp, GradientSnapshot, GradientStop, GradientStopId,
    GradientTransaction,
};
pub use painter::{CanvasCmd, CanvasTriangle, Painter2D, Stroke, flatten_arc, flatten_cubic};
pub use panner::{GridAxis, GridTick, MAX_GRID_LINES, ViewGrid, ViewPanner};

/// One committed edit. The caller decides where to store and replay it.
#[derive(Debug, Clone, PartialEq)]
pub struct EditTransaction<Snapshot> {
    pub before: Snapshot,
    pub after: Snapshot,
}

fn begin_edit<Snapshot: Clone>(before: &mut Option<Snapshot>, current: &Snapshot) -> bool {
    if before.is_some() {
        return false;
    }
    *before = Some(current.clone());
    true
}

fn commit_edit<Snapshot: Clone + PartialEq>(
    before: &mut Option<Snapshot>,
    current: &Snapshot,
) -> Option<EditTransaction<Snapshot>> {
    let before = before.take()?;
    (before != *current).then(|| EditTransaction {
        before,
        after: current.clone(),
    })
}
