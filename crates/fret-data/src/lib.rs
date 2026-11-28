//! Data-driven UI layer for Fret:
//! - Interned [`PathId`] + [`PathOrigin`] reactive [`DataStore`] (`ADR-0002`)
//! - Static-DAG `CompiledExpr` bytecode & topological flush
//! - Declarative `.fret` KDL v2 blueprint parser & 0ms live patch (`ADR-0003`)
//! - Engine-agnostic [`UiSchema`] / [`UiReflect`] reflection bridge (`ADR-0006`)

pub mod asset;
pub mod blueprint;
pub mod expr;
pub mod i18n;
pub mod patch;
pub mod reflect;
pub mod store;
pub mod value;

pub use blueprint::{
    BlueprintError, BlueprintNode, PropExpr, StyleRule, TemplateDef, UiBlueprint, parse_blueprint,
};
pub use reflect::{FieldKind, FieldMeta, UiReflect, UiSchema};
pub use store::DataStore;
pub use value::{
    MountId, PathId, PathInterner, PathKey, PathOrigin, UiValue, UiValueCodec, ValueKind,
};
