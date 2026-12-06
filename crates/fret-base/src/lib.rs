#![forbid(unsafe_code)]
//! Headless control attachment, value transactions, and state projection for Fret.

mod controls;
mod fuzzy;
mod mounted_parts;
mod overlay;
mod port;
mod projector;
mod registry;
mod row_key;
mod runtime;
mod spec;
mod step;
mod surface;
mod typeahead;
mod virtual_axis;
mod write;

pub use fret_core::{
    ChangeReason, FrameClockSample, FrameStage, OccupantEpoch, OccupantId, RoutingVerdict,
    SurfaceWakeDemand, WakeDemand,
};
pub use fret_data::WriterAuthority;
pub use fret_data::schema::{ControlAttachError, ControlAttachErrorKind};
pub use fuzzy::{FuzzyMatch, fuzzy_match};
pub use mounted_parts::MountedParts;
pub use overlay::{DismissAttempt, DismissReason, OverlayOpenState};
pub use port::{LocalSlotId, PortDelta, PortMode, ReadPort, ValuePort};
pub use projector::{ControlProjector, Projection};
pub use registry::{
    CONTROL_SPECS, CONTROL_TAGS, ControlId, PartBinding, PartDelta, PartOwner,
    builtin_descriptor_catalog,
};
pub use row_key::RowKey;
pub use runtime::collection::{Collection, CollectionItem, CommandMatch};
pub use runtime::form::{FieldValidationState, ValidationKey};
pub use runtime::toasts::{Toast, ToastId, ToastPresentation, ToastTimer};
pub use runtime::tree_view::{
    IndentGuideSpan, IndentGuides, StickyParent, TreeRow, TreeRowInfo, TreeView, TreeViewError,
    TreeViewSkin,
};
pub use runtime::{
    BaseDelta, BaseRuntime, ControlEvent, ControlInput, ControlInputSnapshot, ControlState,
    ControlledPort, SemanticDispatch,
};
pub use spec::{
    ControlKind, ControlMetadata, ControlPartSpec, ControlPortSpec, ControlSpec, PartCardinality,
    PartId, PartPlacement, PortKind, PortPhase, ProjectionSpec,
};
pub use step::{ControlReadView, EditOrigin, EditProposal, EffectOp, StepOutput};
pub use surface::UiSurfaceRuntime;
pub use typeahead::Typeahead;
pub use virtual_axis::{
    BandInsert, NodePool, NodeSlotToken, PoolChange, ReadingAnchor, ScrollAlign, ScrollAnchor,
    ScrollFrame, SegmentTree, SizeModel, StickyHeader, VirtualAxis, VirtualAxisError, VirtualFocus,
    VirtualFocusRequest, VirtualPlan,
};
pub use write::{DraftPhase, EditKey, WriteIssue, WriteOutcome, WriteRejection};
