//! Engine-agnostic reflection schema ([`UiSchema`]) and bridge trait ([`UiReflect`]).

use smol_str::SmolStr;

use crate::value::UiValue;

/// Reflection field kind used by editor inspectors without coupling to a specific ECS.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Bool,
    Int {
        min: Option<i64>,
        max: Option<i64>,
    },
    Float {
        min: Option<f64>,
        max: Option<f64>,
        drag_speed: f32,
    },
    Vec3 {
        drag_speed: f32,
    },
    Color,
    String,
    Enum(Vec<SmolStr>),
}

/// Metadata for one reflected field in a [`UiSchema`].
#[derive(Debug, Clone, PartialEq)]
pub struct FieldMeta {
    pub path: SmolStr,
    pub label: SmolStr,
    pub category: Option<SmolStr>,
    pub kind: FieldKind,
    pub read_only: bool,
}

/// Engine-agnostic reflection schema describing an inspectable struct or component.
#[derive(Debug, Clone, PartialEq)]
pub struct UiSchema {
    pub type_name: SmolStr,
    pub fields: Vec<FieldMeta>,
}

/// Zero-coupling reflection bridge implemented by engine components (`nara`, `bevy_reflect`, etc.).
pub trait UiReflect {
    fn schema(&self) -> UiSchema;
    fn get_field(&self, path: &str) -> Option<UiValue>;
    fn set_field(&mut self, path: &str, value: UiValue) -> bool;
}
