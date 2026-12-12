#![forbid(unsafe_code)]
#![warn(missing_docs)]
//! Headless control attachment, value transactions, and state projection for Fret.

mod controls;
mod fuzzy;
pub(crate) mod hover;
use fret_core::layout::logical_axis;
mod mounted_parts;
mod overlay;
pub(crate) mod pending_intent;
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

pub use controls::{CollectionTopology, NavDelegate, SelectionCore};
pub use fret_core::behaviors::selection::{GridNavDelegate, GridTopology, LinearNavDelegate};
pub use fret_core::input::{
    ArenaCandidateId, DragAxis, GestureAdmissionError, GestureDelivery, GestureEvent,
    GestureEvents, GestureId, GestureSpec, PointerSequenceKey,
};
pub use fret_core::{
    ChangeReason, ControlledValue, CoreEditProposal, EditSession, FrameClockSample, FrameStage,
    ItemEligibility, OccupantEpoch, OccupantId, RoutingVerdict, SeatSelectionCursor,
    SelectionDelta, SurfaceWakeDemand, WakeDemand, WakeLease, WakeLeaseId, WakeLeaseSnapshot,
    WakeReason, WakeRegistry,
};
pub use fret_data::WriterAuthority;
pub use fret_data::schema::{ControlAttachError, ControlAttachErrorKind};
pub use fuzzy::{FuzzyMatch, fuzzy_match};
pub use mounted_parts::MountedParts;
pub use overlay::{AnchorSource, DismissAttempt, DismissReason, OverlayOpenState};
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
    AUTOCOMPLETE_OPTIONS_ADAPTER, COMBOBOX_OPTIONS_ADAPTER, COMMAND_PALETTE_OPTIONS_ADAPTER,
    ControlKind, ControlMetadata, ControlPartSpec, ControlPortSpec, ControlSpec,
    LISTBOX_OPTIONS_ADAPTER, PartCardinality, PartId, PartPlacement, PortKind, PortPhase,
    ProjectionSpec, SELECT_OPTIONS_ADAPTER, VIRTUAL_ROW_RESET,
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

#[doc(hidden)]
mod public_boundary_contracts {
    //! Controller operations enter through [`crate::BaseRuntime`].
    //!
    //! ```compile_fail,E0603
    //! use fret_base::controls::Behavior;
    //! ```
    //!
    //! ```compile_fail,E0603
    //! use fret_base::write::Draft;
    //! ```
    //!
    //! ```compile_fail,E0616
    //! fn mutate(control: &mut fret_base::ControlState) {
    //!     control.root = Default::default();
    //! }
    //! ```
}
