//! Hostless reflection inspector, color picker, and project-asset picker.
//!
//! Callers supply reflected targets, a transaction sink, and authored skins. Native skins read
//! descriptor-backed outputs and send edit requests to the controller.

#![forbid(unsafe_code)]

pub mod asset;
mod collections;
pub mod color;
mod inspector;
mod native;
mod skin;
mod transaction;
mod view;
mod widgets;

pub use collections::{DraftId, ListEdit, MapKeyDraft};
pub use fret_base::WriteRejection;
pub use inspector::{ColorEditTarget, InspectorController, InspectorPin};
pub use native::{InspectorModel, NativeInspectorParts};
pub use skin::{InspectorAction, InspectorParts, InspectorSkinError};
pub use transaction::{
    DocumentEdit, DocumentId, EditHistory, EditReceipt, EditValue, HistoryEntry, HistorySink,
    InspectorTargets, MergeMode, ReflectedSink, TargetEdit, TargetId, TargetRef, TransactionSink,
};
pub use view::{
    ChannelView, Consensus, FieldDraft, FieldView, GroupId, InspectorView, KeyframeMark,
    OverrideState, ReasonId, SchemaId, SectionFolds, SectionView,
};
pub use widgets::{FieldKindId, FieldWidget, FieldWidgetKind, FieldWidgetRegistry};
