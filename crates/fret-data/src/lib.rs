//! Reactive data, declarative blueprints, and reflection for Fret.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[allow(missing_docs, reason = "owned by the action wire API track")]
mod action_wire;
pub mod asset;
#[cfg(feature = "atlas")]
pub mod atlas;
pub mod blueprint;
mod environment;
pub mod expr;
pub mod frame;
mod handles;
#[cfg(feature = "hot-reload")]
pub mod hot_reload;
pub mod i18n;
mod lowering;
mod macros;
mod motion;
pub mod patch;
pub mod reflect;
pub mod runtime;
/// Admission policies and resource quotas for mounted UI.
#[allow(missing_docs, reason = "owned by the mount profile API track")]
pub mod sandbox;
pub mod schema;
pub mod store;
pub mod value;
pub mod wire;
pub use action_wire::{ActionWireEnvelope, ActionWireError, ActionWirePayload};
pub use asset::{ResourceStatus, SymbolKind, TextureResolution, VisibleBinding};
pub use blueprint::{
    BlueprintEntry, BlueprintError, BlueprintNode, Diagnostic, PropExpr, SourceSnapshot,
    SourceSpan, SourceStore, UiBlueprint,
};
#[cfg(feature = "source")]
pub use blueprint::{parse_blueprint, parse_blueprint_document, parse_blueprint_with_file_id};

// Keep the source limit type used by the sandbox policy available to portable hosts.
#[cfg(not(feature = "source"))]
extern crate self as fret_syntax;
#[cfg(not(feature = "source"))]
pub use blueprint::ParseLimits;
#[cfg(not(feature = "source"))]
pub(crate) use blueprint::value_name as is_value_name;
pub use environment::{Breakpoints, ColorScheme, SurfaceEnvironment};
pub use fret_core::{ActionId, ActionInterner, UiAction};
#[cfg(feature = "source")]
pub use fret_syntax::ParseLimits;
pub use handles::{ChannelPath, ChannelScalar, ReadChannelPath, ReadScopedPath};
pub use patch::{
    ContainerAxisProof, EditorSubmitProvenance, GuardedRowAction, GuardedVirtualDrop, InstanceId,
    PublicationStage, PublishBatchId, SlotId, SlotToken, VirtualRowPool, VirtualRowPoolError,
    WriterAuthority,
};
pub use reflect::{FieldKind, FieldMeta, FieldRejection, UiReflect, UiSchema};
pub use sandbox::{
    ActionPermission, BlueprintDraft, GpuAdmissionLimits, GpuAdmissionResource, GpuSurfaceBounds,
    MountProfile, NodeAddress, PatchOp, SandboxLimit, SandboxLimits, SandboxPolicy, SandboxTags,
    ValidationIssue, ValidationKind,
};
pub use schema::sha256::digest_bytes as sha256_digest;
pub use store::{DataSnapshot, DataStore};
pub use value::{
    MountId, PathId, PathInterner, PathKey, PathOrigin, PathPrivacy, UiValue, UiValueCodec,
    ValueKey, ValueKeyError, ValueKind,
};

#[doc(hidden)]
mod public_boundary_contracts {
    //! Mounting and patching enter through the public admission APIs.
    //!
    //! ```compile_fail,E0603
    //! use fret_data::patch::mount_internal;
    //! ```
    //!
    //! ```compile_fail,E0603
    //! use fret_data::patch::MountChanges;
    //! ```
    //!
    //! ```compile_fail,E0624
    //! let mut store = fret_data::DataStore::new();
    //! let _ = store.replace_computed_internal(std::iter::empty());
    //! ```
}
