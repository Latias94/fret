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
    DismissAttempt, DismissReason, DomainHit, DomainHitRegistration, Layer, LayerKind, LayerStack,
    MountTimer, OutsidePressPolicy, PortalClip, PortalHost, PortalModal,
};
pub use motion::{
    Animation, AnimationDirection, AnimationFill, AnimationIterations, AnimationMarker, Curve,
    FlipState, KeyframeError, KeyframeTrack, MarkerEvent, MaterialParam, MotionProperty,
    SpringState, TransitionSpec,
};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use placement::LayerFit;
pub(crate) use placement::PlacementConstraints;
pub use placement::{
    PlacedLayer, Placement, PlacementAdjustments, PlacementAlign, PlacementSide, PlacementSize,
    PlacementTarget, compute_placement,
};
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
    pub enum KeepLifecycle { #[default] Keep, Release, Destroy, }
    #[derive(Clone, Copy, PartialEq, Eq, Default)]
    pub enum SelectionMode { #[default] Single, Multiple, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum SelectionOp { Replace, Toggle, Extend, }
}

pub type RowKey = SmolStr;

accessors! {
    fn rect_axes(rect: Rect) -> [[f32; 2]; 2] = [[rect.x, rect.width], [rect.y, rect.height]];
    fn axis_overflow([origin, extent]: [f32; 2], [start, len]: [f32; 2]) -> [f32; 2] =
        [origin - start, start + len - origin - extent].map(|gap| gap.max(0.0));
    fn finite(value: f32) -> f32 = if value.is_finite() { value } else { 0.0 };
}
