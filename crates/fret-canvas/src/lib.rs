//! Hostless canvas painting, navigation, and editor models.

#![forbid(unsafe_code)]

pub mod curve;
mod geometry;
pub mod gradient;
pub mod painter;
pub mod panner;
pub mod path;
pub mod routing;
pub mod selection;
pub mod stroke;

pub use curve::{
    BezierCurve, CurveKey, CurveKeyId, CurveSnapshot, CurveTransaction, TangentMode, TangentSide,
};
pub use gradient::{
    GradientInterpolation, GradientRamp, GradientSnapshot, GradientStop, GradientStopId,
    GradientTransaction,
};
pub use painter::{CanvasCmd, CanvasTriangle, Painter2D, Stroke};
pub use panner::{GridAxis, GridTick, MAX_GRID_LINES, ViewGrid, ViewPanner};
pub use path::{
    FlattenedEdge, PathBuilder, PathHit, PathSample, VectorPath, flatten_arc, flatten_cubic,
    hit_test_cubic, hit_test_path, hit_test_polyline, sample_cubic_at_arc_fraction,
    sample_cubic_at_t,
};
pub use routing::{
    arrowhead_polygon, cubic_wire, offset_bidirectional_cubic, offset_bidirectional_line,
    self_loop_cubic, smooth_step_path,
};
pub use selection::{SelectionLasso, SelectionMatch, SelectionRect};
pub use stroke::{StrokeBatch, StrokeDash, StrokeMesh, StrokeOptions, StrokePaint, StrokeVertex};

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
