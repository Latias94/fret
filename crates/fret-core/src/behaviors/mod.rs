//! Composable behavior state and paint-only motion for retained trees.

pub mod edit_session;
mod focus;
mod layers;
mod motion;
mod placement;
pub mod scope;
pub mod selection;
pub mod tooltip;
pub mod wake;

pub use crate::layout::{AnchorPlacement, AnchorPlacementSpec};
pub use crate::tree::{PanelExit, PanelPresence};
pub use edit_session::{
    ControlledValue, CoreEditProposal, EditAddress, EditSession, TransactionSink,
    TransactionTargetStatus, WriterAuthority,
};
pub use focus::{
    ControllerGlyphFamily, FocusCause, FocusDirection, FocusRecovery, FocusScope, FocusStep,
    Interaction, NavContinuation, NavNeighbors, NavTarget, NavTrap, RovingFocus, SpatialNav,
};
pub use focus::{LogicalFocusRestore, LogicalFocusRow};
pub use layers::{
    ChildExitPolicy, DismissAttempt, DismissReason, DomainHit, DomainHitRegistration, FloatingSpec,
    Layer, LayerKind, LayerStack, MountTimer, OpenPresentation, OpeningId, OutsidePressPolicy,
    PortalClip, PortalHost, PortalModal, PortalSpec, PresentationDestination, PresentationSeat,
    PresentationSource, PresentationUpdate,
};
pub use motion::{
    Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
    FlipState, KeyframeError, KeyframeTrack, MarkerEvent, MaterialParam, MotionProperty,
    SpringState, TransitionSpec,
};
pub use placement::{
    BehindPolicy, FallbackStrategy, FitPlan, FitStatus, FloatingEngine, GeometryInput,
    OffscreenPolicy, PlacedLayer, Placement, PlacementAdjustments, PlacementAlign,
    PlacementConfigError, PlacementConstraints, PlacementOutcome, PlacementPipeline, PlacementSide,
    PlacementSize, PlacementStatus, PlacementStep, PlacementTarget, PlacementVisibility,
    compute_placement,
};
pub(crate) use placement::{LayerGeometry, PlacementMeasure, PlacementMeasurement};
pub use scope::{
    FocusScopeBranch, InputRoutePolicy, PopupHopCredential, RoutingVerdict, ScopeExtent, ScopeId,
    ScopeKind, ScopePolicy, ScopeTree,
};
pub use selection::{
    CollectionTopology, ItemEligibility, NavDelegate, SeatSelectionCursor, SelectionCore,
    SelectionDelta,
};

pub(crate) use focus::FocusState;
pub(crate) use motion::MotionState;
pub use tooltip::Tooltip;

use fret_render::Rect;
use smol_str::SmolStr;

use crate::tree::{accessors, records};

records! {
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Retention policy for an inactive tab panel.
    pub enum KeepLifecycle {
        /// Keep the panel mounted with its bindings active.
        #[default]
        Keep,
        /// Retain the panel while suspending inactive bindings.
        Release,
        /// Unmount an inactive panel and rebuild it on demand.
        Destroy,
    }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    /// Number of items a collection permits in its selection.
    pub enum SelectionMode {
        /// At most one item can be selected.
        #[default]
        Single,
        /// More than one item can be selected.
        Multiple,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Requested change to the selection of a collection.
    pub enum SelectionOp {
        /// Select the target in place of the current selection.
        Replace,
        /// Invert whether the target is selected.
        Toggle,
        /// Select an ordered range from the seat's selection anchor to the target.
        Extend,
    }
}

/// Stable logical key of a row, independent of its retained node or current index.
pub type RowKey = SmolStr;

accessors! {
    fn rect_axes(rect: Rect) -> [[f32; 2]; 2] = [[rect.x, rect.width], [rect.y, rect.height]];
    fn axis_overflow([origin, extent]: [f32; 2], [start, len]: [f32; 2]) -> [f32; 2] =
        [origin - start, start + len - origin - extent].map(|gap| gap.max(0.0));
    fn finite(value: f32) -> f32 = if value.is_finite() { value } else { 0.0 };
}
