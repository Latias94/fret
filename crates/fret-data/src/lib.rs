//! Reactive data, declarative KDL blueprints, and reflection for Fret.

pub mod asset;
pub mod blueprint;
pub mod expr;
pub mod i18n;
mod macros;
mod motion;
pub mod patch;
pub mod reflect;
pub mod store;
pub mod value;
pub use blueprint::{BlueprintError, BlueprintNode, PropExpr, UiBlueprint, parse_blueprint};
pub use fret_core::{ActionId, ActionInterner};
pub use reflect::{FieldKind, FieldMeta, UiReflect, UiSchema};
pub use store::DataStore;
pub use value::{
    MountId, PathId, PathInterner, PathKey, PathOrigin, UiValue, UiValueCodec, ValueKey,
    ValueKeyError, ValueKind,
};
