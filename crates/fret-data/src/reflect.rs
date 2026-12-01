//! Engine-agnostic reflection schema ([`UiSchema`]) and bridge trait ([`UiReflect`]).

use std::borrow::Cow;

pub use smol_str::SmolStr;
use smol_str::format_smolstr;

use crate::{macros::data_records, value::UiValue};

data_records! {
    /// Reflection field kind used by editor inspectors without coupling to a specific ECS.
    #[non_exhaustive]
    [Clone, PartialEq] pub enum FieldKind {
        Bool,
        Int { min: Option<i64>, max: Option<i64> },
        Float { min: Option<f64>, max: Option<f64>, drag_speed: f32 },
        Vec3 { drag_speed: f32 },
        Color,
        String,
        Enum(Vec<SmolStr>),
        Vec2 { drag_speed: f32 },
        Vec4 { drag_speed: f32 },
        Optional(Box<Self>),
        List(Box<Self>),
        Map { key: Box<Self>, value: Box<Self> },
        Record(UiSchema),
    }
    /// Metadata for one reflected field in a [`UiSchema`].
    [Clone, PartialEq] pub struct FieldMeta {
        pub path: SmolStr,
        pub label: SmolStr,
        pub category: Option<SmolStr>,
        pub kind: FieldKind,
        pub read_only: bool,
        pub unit: Option<SmolStr>,
        pub precision: Option<u8>,
        pub step: Option<f64>,
        pub tooltip: Option<SmolStr>,
    }
    /// Engine-agnostic reflection schema describing an inspectable struct or component.
    [Clone, PartialEq] pub struct UiSchema { pub type_name: SmolStr, pub fields: Vec<FieldMeta> }
}

/// Zero-coupling reflection bridge implemented by engine components (`nara`, `bevy_reflect`, etc.).
///
/// Leaf paths use `record.field`, `list[0]`, and [`map_entry_path`]. A present optional uses
/// the same path as its payload. Implementations can expose aggregate `UiValue::List` and
/// `UiValue::Object` snapshots for recording structural changes in undo history.
pub trait UiReflect {
    fn schema(&self) -> Cow<'static, UiSchema>;
    fn get_field(&self, path: &str) -> Option<UiValue>;
    /// Applies a reflected value. Returning `false` leaves the field unchanged.
    fn set_field(&mut self, path: &str, value: UiValue) -> bool;

    /// Reads optional presence. Override for aggregate values to avoid creating a snapshot.
    fn is_present(&self, path: &str) -> bool {
        self.get_field(path)
            .is_some_and(|value| value != UiValue::Null)
    }

    /// Inserts a default payload or removes the current one. Returns whether the operation is supported.
    fn set_present(&mut self, _path: &str, _present: bool) -> bool {
        false
    }

    /// Reads a list's length. Override to expose the shape without copying its elements.
    fn list_len(&self, path: &str) -> Option<usize> {
        self.get_field(path)?.as_list().map(<[UiValue]>::len)
    }

    fn list_push_default(&mut self, _path: &str) -> bool {
        false
    }

    fn list_remove(&mut self, _path: &str, _index: usize) -> bool {
        false
    }

    /// Moves an item to its final index, preserving the relative order of other items.
    fn list_move(&mut self, _path: &str, _from: usize, _to: usize) -> bool {
        false
    }

    /// Returns canonical key strings. Override for maps whose native keys are not strings.
    fn map_keys(&self, path: &str) -> Option<Vec<SmolStr>> {
        Some(self.get_field(path)?.as_object()?.keys().cloned().collect())
    }
}

/// Joins a map field path and its canonical key, escaping punctuation in the key.
pub fn map_entry_path(path: &str, key: &str) -> SmolStr {
    format_smolstr!("{path}[{key:?}]")
}
