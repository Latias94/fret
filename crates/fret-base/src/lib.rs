#![forbid(unsafe_code)]
//! Headless control attachment, value transactions, and state projection for Fret.

mod controls;
mod overlay;
mod port;
mod projector;
mod registry;
mod runtime;
mod spec;
mod write;

pub use fret_data::schema::{ControlAttachError, ControlAttachErrorKind};
pub use overlay::{DismissAttempt, DismissReason, OverlayOpenState};
pub use port::{LocalSlotId, PortDelta, PortMode, ReadPort, ValuePort};
pub use projector::ControlProjector;
pub use registry::{CONTROL_SPECS, CONTROL_TAGS, ControlId, PartBinding, PartDelta, PartOwner};
pub use runtime::{BaseDelta, BaseRuntime, ControlEvent, ControlInput, ControlState};
pub use spec::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlSpec, PartCardinality, PartId,
    PartPlacement, PortKind, ProjectionSpec,
};
pub use write::{DraftPhase, EditKey, WriteIssue, WriteOutcome, WriteRejection};
