//! Reactive data, declarative blueprints, and reflection for Fret.

mod action_wire;
pub mod asset;
#[cfg(feature = "atlas")]
pub mod atlas;
pub mod blueprint;
mod environment;
pub mod expr;
pub mod frame;
mod handles;
pub mod hot_reload;
pub mod i18n;
mod lowering;
mod macros;
mod motion;
pub mod patch;
pub mod reflect;
pub mod sandbox;
pub mod schema;
pub mod store;
pub mod value;
pub use action_wire::{ActionWireEnvelope, ActionWireError, ActionWirePayload};
pub use asset::{ResourceStatus, SymbolKind, TextureResolution, VisibleBinding};
pub use blueprint::{
    BlueprintEntry, BlueprintError, BlueprintNode, Diagnostic, PropExpr, SourceSnapshot,
    SourceSpan, SourceStore, UiBlueprint, parse_blueprint, parse_blueprint_document,
    parse_blueprint_with_file_id,
};
pub use environment::{Breakpoints, ColorScheme, SurfaceEnvironment};
pub use fret_core::{ActionId, ActionInterner, UiAction};
pub use handles::{ChannelPath, ChannelScalar, ReadChannelPath, ReadScopedPath};
pub use patch::{
    ContainerAxisProof, EditorSubmitProvenance, GuardedRowAction, GuardedVirtualDrop, InstanceId,
    PublicationStage, PublishBatchId, SlotId, SlotToken, VirtualRowPool, VirtualRowPoolError,
    WriterAuthority,
};
pub use reflect::{FieldKind, FieldMeta, FieldRejection, UiReflect, UiSchema};
pub use sandbox::{
    ActionPermission, BlueprintDraft, GpuAdmissionLimits, GpuAdmissionResource, GpuSurfaceBounds,
    NodeAddress, PatchOp, SandboxLimit, SandboxLimits, SandboxPolicy, SandboxTags, ValidationIssue,
    ValidationKind,
};
pub use store::{DataSnapshot, DataStore};
pub use value::{
    MountId, PathId, PathInterner, PathKey, PathOrigin, PathPrivacy, UiValue, UiValueCodec,
    ValueKey, ValueKeyError, ValueKind,
};
