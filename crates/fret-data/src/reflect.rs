//! Engine-agnostic reflection schema ([`UiSchema`]) and bridge trait ([`UiReflect`]).

use std::borrow::Cow;

use fret_core::value::VectorChannel;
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
        /// A linear RGBA color with an editable alpha channel.
        Color,
        /// A linear color whose alpha is preserved by the inspector.
        Rgb,
        /// A stable asset reference stored as a string. An empty filter accepts any asset type.
        Asset { types: Vec<SmolStr> },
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

/// One editable component of a reflected vector or color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelMeta {
    pub channel: VectorChannel,
    pub label: &'static str,
}

const VECTOR_CHANNELS: [ChannelMeta; 4] = [
    ChannelMeta {
        channel: VectorChannel::X,
        label: "X",
    },
    ChannelMeta {
        channel: VectorChannel::Y,
        label: "Y",
    },
    ChannelMeta {
        channel: VectorChannel::Z,
        label: "Z",
    },
    ChannelMeta {
        channel: VectorChannel::W,
        label: "W",
    },
];

const COLOR_CHANNELS: [ChannelMeta; 4] = [
    ChannelMeta {
        channel: VectorChannel::X,
        label: "R",
    },
    ChannelMeta {
        channel: VectorChannel::Y,
        label: "G",
    },
    ChannelMeta {
        channel: VectorChannel::Z,
        label: "B",
    },
    ChannelMeta {
        channel: VectorChannel::W,
        label: "A",
    },
];

impl FieldKind {
    pub fn channels(&self) -> &'static [ChannelMeta] {
        match self {
            Self::Vec2 { .. } => &VECTOR_CHANNELS[..2],
            Self::Vec3 { .. } => &VECTOR_CHANNELS[..3],
            Self::Vec4 { .. } => &VECTOR_CHANNELS,
            Self::Rgb => &COLOR_CHANNELS[..3],
            Self::Color => &COLOR_CHANNELS,
            _ => &[],
        }
    }

    pub fn accepts_asset_type(&self, asset_type: &str) -> bool {
        matches!(self, Self::Asset { types } if types.is_empty() || types.iter().any(|kind| kind == asset_type))
    }

    fn accepts_value(&self, value: &UiValue) -> bool {
        match (self, value) {
            (Self::Bool, UiValue::Bool(_))
            | (Self::Int { .. }, UiValue::I64(_))
            | (Self::Float { .. }, UiValue::F64(_))
            | (Self::Vec2 { .. }, UiValue::Vec2(_))
            | (Self::Vec3 { .. }, UiValue::Vec3(_))
            | (Self::Vec4 { .. }, UiValue::Vec4(_))
            | (Self::Color | Self::Rgb, UiValue::Color(_))
            | (Self::String | Self::Asset { .. }, UiValue::Str(_))
            | (Self::Optional(_), UiValue::Null)
            | (Self::Record(_), UiValue::Object(_)) => true,
            (Self::Enum(options), UiValue::Str(text)) => {
                options.iter().any(|option| option == text.as_ref())
            }
            (Self::Optional(inner), value) => inner.accepts_value(value),
            (Self::List(inner), UiValue::List(values)) => {
                values.iter().all(|value| inner.accepts_value(value))
            }
            (Self::Map { value, .. }, UiValue::Object(values)) => {
                values.values().all(|entry| value.accepts_value(entry))
            }
            _ => false,
        }
    }
}

/// A reflected write described without mutating its target.
#[derive(Debug, Clone, Copy)]
pub enum ReflectedWrite<'a> {
    SetField(&'a UiValue),
    RemoveOptional,
    SetOverride(Option<&'a UiValue>),
    SetKeyframe(Option<&'a UiValue>),
}

impl ReflectedWrite<'_> {
    /// Checks schema writability, value kind, and the object's own write restrictions.
    pub fn preflight(self, object: &dyn UiReflect, path: &str) -> bool {
        let schema = object.schema();
        let Some(kind) = writable_kind(object, &schema, path, path) else {
            return false;
        };
        let supported = match self {
            Self::SetField(value) => kind.accepts_value(value),
            Self::RemoveOptional => matches!(kind, FieldKind::Optional(_)),
            Self::SetOverride(value) => {
                object.field_override(path).is_some()
                    && value.is_none_or(|value| kind.accepts_value(value))
            }
            Self::SetKeyframe(value) => {
                object.field_keyframe(path).is_some()
                    && value.is_none_or(|value| kind.accepts_value(value))
            }
        };
        supported && object.allows_write(path, self)
    }
}

fn writable_kind<'a>(
    object: &dyn UiReflect,
    schema: &'a UiSchema,
    path: &str,
    remaining: &str,
) -> Option<&'a FieldKind> {
    let (field, tail) = schema
        .fields
        .iter()
        .filter_map(|field| {
            let tail = remaining.strip_prefix(field.path.as_str())?;
            (tail.is_empty() || tail.starts_with(['.', '['])).then_some((field, tail))
        })
        .max_by_key(|(field, _)| field.path.len())?;
    (!field.read_only)
        .then(|| descend_kind(object, &field.kind, path, tail))
        .flatten()
}

fn descend_kind<'a>(
    object: &dyn UiReflect,
    kind: &'a FieldKind,
    path: &str,
    tail: &str,
) -> Option<&'a FieldKind> {
    if object
        .read_only_reason(&path[..path.len() - tail.len()])
        .is_some()
    {
        return None;
    }
    if tail.is_empty() {
        return Some(kind);
    }
    match kind {
        FieldKind::Optional(inner) => descend_kind(object, inner, path, tail),
        FieldKind::Record(schema) => writable_kind(object, schema, path, tail.strip_prefix('.')?),
        FieldKind::List(inner) => {
            let (index, tail) = tail.strip_prefix('[')?.split_once(']')?;
            index.parse::<usize>().ok()?;
            descend_kind(object, inner, path, tail)
        }
        FieldKind::Map { value, .. } => descend_kind(object, value, path, map_tail(tail)?),
        _ => None,
    }
}

fn map_tail(path: &str) -> Option<&str> {
    let mut chars = path.strip_prefix("[\"")?.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next()?;
            }
            '"' => return chars.as_str().strip_prefix(']'),
            _ => {}
        }
    }
    None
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

    /// Checks application-specific restrictions on a proposed write without changing the object.
    /// This runs after schema validation. Restrictions that depend on other writes in the same
    /// transaction may still be checked by the setters during application.
    fn allows_write(&self, _path: &str, _write: ReflectedWrite<'_>) -> bool {
        true
    }

    /// Explains an instance-specific restriction. A reason makes the field read-only.
    fn read_only_reason(&self, _path: &str) -> Option<SmolStr> {
        None
    }

    /// Returns the local override in the field's value kind. `Some(None)` means it inherits.
    /// Return `None` for fields without override support.
    fn field_override(&self, _path: &str) -> Option<Option<UiValue>> {
        None
    }

    /// Restores an override snapshot, or inherits the value when `value` is `None`.
    /// Returning `false` leaves the field unchanged.
    fn set_field_override(&mut self, _path: &str, _value: Option<UiValue>) -> bool {
        false
    }

    /// Returns the keyframe snapshot in the field's value kind. `Some(None)` means there is no
    /// keyframe there. Return `None` for fields without keyframe support.
    fn field_keyframe(&self, _path: &str) -> Option<Option<UiValue>> {
        None
    }

    /// Restores a keyframe snapshot, or removes the keyframe when `value` is `None`.
    /// Returning `false` leaves the field unchanged.
    fn set_field_keyframe(&mut self, _path: &str, _value: Option<UiValue>) -> bool {
        false
    }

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
