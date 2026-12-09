//! Hostless canvas painting, navigation, and editor models.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use fret_core::{EditSession, TransactionId};

pub mod curve;
mod curve_sdf;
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
pub use curve_sdf::{CURVE_SDF_SHADER_WGSL, SdfCurveInstance};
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

#[doc(hidden)]
mod public_boundary_contracts {
    //! The path tessellators are exposed at the crate root and in `path`.
    //!
    //! ```compile_fail,E0603
    //! use fret_canvas::painter::flatten_cubic;
    //! ```
    //!
    //! ```compile_fail,E0603
    //! use fret_canvas::painter::flatten_arc;
    //! ```
}

/// The baseline and proposal of a gesture. The caller owns acceptance and history.
#[derive(Debug, Clone, PartialEq)]
pub struct EditTransaction<Snapshot> {
    /// Snapshot captured at the beginning of the gesture.
    pub before: Snapshot,
    /// Proposed snapshot at the end of the gesture.
    pub after: Snapshot,
}

/// Identifies one opening of a gesture on one Canvas model, even if the model moves in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasGesture {
    instance: TransactionId,
    gesture: TransactionId,
}

#[derive(Debug)]
struct SnapshotEdit<Snapshot> {
    current: Snapshot,
    instance: Option<TransactionId>,
    // Live edits mutate the displayed draft in place. The session owns the Begin snapshot.
    session: EditSession<Snapshot, ()>,
}

impl<Snapshot: Clone + PartialEq> SnapshotEdit<Snapshot> {
    fn new(current: Snapshot) -> Self {
        Self {
            current,
            instance: None,
            session: EditSession::default(),
        }
    }

    fn current_mut(&mut self) -> &mut Snapshot {
        if let Some(tx) = self.session.active_tx() {
            self.session.update_live(tx, ());
        }
        &mut self.current
    }

    fn begin(&mut self) -> bool {
        if self.session.is_active() {
            return false;
        }
        self.instance.get_or_insert_with(TransactionId::allocate);
        let gesture = TransactionId::allocate();
        self.session.begin(gesture, self.current.clone(), ())
    }

    fn active_gesture(&self) -> Option<CanvasGesture> {
        Some(CanvasGesture {
            instance: self.instance?,
            gesture: self.session.active_tx()?,
        })
    }

    fn gesture_changed(&self) -> bool {
        self.baseline()
            .is_some_and(|before| before != &self.current)
    }

    fn baseline(&self) -> Option<&Snapshot> {
        self.session.baseline()
    }

    fn pending_transaction(&self) -> Option<EditTransaction<Snapshot>> {
        let before = self.baseline()?;
        (before != &self.current).then(|| EditTransaction {
            before: before.clone(),
            after: self.current.clone(),
        })
    }

    fn finish(&mut self) -> Option<Snapshot> {
        let (baseline, ()) = self.session.commit(self.session.active_tx()?)?;
        Some(baseline)
    }

    fn commit(&mut self) -> Option<EditTransaction<Snapshot>> {
        let before = self.finish()?;
        (before != self.current).then(|| EditTransaction {
            before,
            after: self.current.clone(),
        })
    }

    fn cancel(&mut self) -> Option<Snapshot> {
        self.session.cancel(self.session.active_tx()?)
    }

    fn rollback(&mut self) -> bool {
        let Some(baseline) = self.cancel() else {
            return false;
        };
        self.current = baseline;
        true
    }

    fn restore(&mut self, snapshot: &Snapshot) {
        let _ = self.cancel();
        self.current.clone_from(snapshot);
    }

    fn can_replay(&self, edit: &EditTransaction<Snapshot>) -> bool {
        !self.session.is_active() && (self.current == edit.after || self.current == edit.before)
    }
}
