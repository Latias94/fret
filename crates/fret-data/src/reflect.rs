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
        /// A reflected boolean.
        Bool,
        /// A signed integer with optional edit bounds.
        Int {
            /// Inclusive lower bound, if supplied.
            min: Option<i64>,
            /// Inclusive upper bound, if supplied.
            max: Option<i64>
        },
        /// An unsigned integer with optional edit bounds.
        UInt {
            /// Inclusive lower bound, if supplied.
            min: Option<u64>,
            /// Inclusive upper bound, if supplied.
            max: Option<u64>
        },
        /// A floating-point number with optional edit bounds.
        Float {
            /// Inclusive lower bound, if supplied.
            min: Option<f64>,
            /// Inclusive upper bound, if supplied.
            max: Option<f64>,
            /// Value delta per logical unit of dragging.
            drag_speed: f32
        },
        /// A three-component floating-point vector.
        Vec3 {
            /// Value delta per logical unit of dragging a channel.
            drag_speed: f32
        },
        /// A linear RGBA color with an editable alpha channel.
        Color,
        /// A linear color whose alpha is preserved by the inspector.
        Rgb,
        /// A stable asset reference stored as a string. An empty filter accepts any asset type.
        Asset {
            /// Accepted asset types. An empty list admits all types.
            types: Vec<SmolStr>
        },
        /// A reflected UTF-8 string.
        String,
        /// A closed choice among named alternatives.
        Enum(Vec<SmolStr>),
        /// A two-component floating-point vector.
        Vec2 {
            /// Value delta per logical unit of dragging a channel.
            drag_speed: f32
        },
        /// A four-component floating-point vector.
        Vec4 {
            /// Value delta per logical unit of dragging a channel.
            drag_speed: f32
        },
        /// A value that may be absent.
        Optional(Box<Self>),
        /// A list with a homogeneous element schema.
        List(Box<Self>),
        /// A map with a key schema and a value schema.
        Map {
            /// Schema of the native key.
            key: Box<Self>,
            /// Schema of each map value.
            value: Box<Self>
        },
        /// A nested schema of named fields.
        Record(UiSchema),
    }
    /// Metadata for one reflected field in a [`UiSchema`].
    [Clone, PartialEq] pub struct FieldMeta {
        /// Path used to address the field on the object.
        pub path: SmolStr,
        /// Display label for the inspector.
        pub label: SmolStr,
        /// Optional category for grouping related fields.
        pub category: Option<SmolStr>,
        /// Value kind and editor constraints.
        pub kind: FieldKind,
        /// Whether the object exposes this field as read-only.
        pub read_only: bool,
        /// Optional display unit for the value.
        pub unit: Option<SmolStr>,
        /// Optional decimal precision for presentation.
        pub precision: Option<u8>,
        /// Optional increment for stepped editing.
        pub step: Option<f64>,
        /// Optional help text shown with the field.
        pub tooltip: Option<SmolStr>,
    }
    /// Engine-agnostic reflection schema describing an inspectable struct or component.
    [Clone, PartialEq] pub struct UiSchema {
        /// Display name of the reflected type.
        pub type_name: SmolStr,
        /// Fields in the adapter's display order.
        pub fields: Vec<FieldMeta>
    }
    /// A stable validation code and a human-readable message for a rejected reflected write.
    [Clone, PartialEq, Eq] pub struct FieldRejection {
        /// Stable rejection code for programmatic handling.
        pub code: SmolStr,
        /// Human-readable description shown with the rejected draft.
        pub message: SmolStr
    }
}

/// One editable component of a reflected vector or color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelMeta {
    /// Channel supplied to the vector or color accessor.
    pub channel: VectorChannel,
    /// Display label of the component.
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
    /// Returns the editable channels in display order.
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

    /// Reports whether the asset filter allows the supplied type name.
    pub fn accepts_asset_type(&self, asset_type: &str) -> bool {
        matches!(self, Self::Asset { types } if types.is_empty() || types.iter().any(|kind| kind == asset_type))
    }

    /// Checks every nonempty asset reference declared by this value's schema.
    pub fn asset_references_match(
        &self,
        value: &UiValue,
        check: &mut impl FnMut(&str, &Self) -> bool,
    ) -> bool {
        match (self, value) {
            (Self::Asset { .. }, UiValue::Str(reference)) => {
                reference.is_empty() || check(reference, self)
            }
            (Self::Asset { .. }, _) => false,
            (Self::Optional(_), UiValue::Null) => true,
            (Self::Optional(inner), value) => inner.asset_references_match(value, check),
            (Self::List(inner), UiValue::List(values)) => values
                .iter()
                .all(|value| inner.asset_references_match(value, check)),
            (Self::Map { key, value }, UiValue::Object(entries)) => {
                let key = key.optional_payload();
                entries.iter().all(|(name, entry)| {
                    (!matches!(key, Self::Asset { .. }) || name.is_empty() || check(name, key))
                        && value.asset_references_match(entry, check)
                })
            }
            (Self::Record(schema), UiValue::Object(entries)) => {
                entries.iter().all(|(path, entry)| {
                    schema
                        .field_kind(path)
                        .is_none_or(|kind| kind.asset_references_match(entry, check))
                })
            }
            _ => true,
        }
    }

    fn optional_payload(&self) -> &Self {
        let mut kind = self;
        while let Self::Optional(inner) = kind {
            kind = inner;
        }
        kind
    }

    /// Checks the reflected value representation, including optional payloads and enum members.
    /// Domain restrictions and aggregate key decoding are the object's responsibility.
    pub fn accepts_value(&self, value: &UiValue) -> bool {
        match (self, value) {
            (Self::Bool, UiValue::Bool(_))
            | (Self::Int { .. }, UiValue::I64(_))
            | (Self::UInt { .. }, UiValue::U64(_))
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

impl UiSchema {
    /// Looks up the declared kind of a field, collection entry, or nested field path.
    pub fn field_kind(&self, path: &str) -> Option<&FieldKind> {
        find_kind(self, path, path, None)
    }
}

/// A host-defined keyframe location for a reflected target and field. It stays valid across
/// playhead moves and identifies the same location even when no key exists there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyframeAddress(pub u64);

/// A reflected write described without mutating its target.
#[derive(Debug, Clone, Copy)]
pub enum ReflectedWrite<'a> {
    /// Replace the value at the field path.
    SetField(&'a UiValue),
    /// Remove an optional field's payload.
    RemoveOptional,
    /// Set a local override or restore inheritance with `None`.
    SetOverride(Option<&'a UiValue>),
    /// Set a keyframe at the current location or delete it with `None`.
    SetKeyframe(Option<&'a UiValue>),
    /// Set or delete a keyframe at a previously captured location.
    SetKeyframeAt(KeyframeAddress, Option<&'a UiValue>),
}

impl<'a> ReflectedWrite<'a> {
    /// Checks schema writability, value kind, and the object's own write restrictions.
    pub fn preflight(self, object: &dyn UiReflect, path: &str) -> bool {
        let schema = object.schema();
        let Some(kind) = find_kind(&schema, path, path, Some(object)) else {
            return false;
        };
        self.preflight_kind(object, path, kind)
    }

    /// Checks a reflected write and validates its nonempty asset references with the caller.
    pub fn preflight_with_assets(
        self,
        object: &dyn UiReflect,
        path: &str,
        mut check: impl FnMut(&str, &FieldKind) -> bool,
    ) -> bool {
        let schema = object.schema();
        let Some(kind) = find_kind(&schema, path, path, Some(object)) else {
            return false;
        };
        self.preflight_kind(object, path, kind)
            && self
                .payload()
                .is_none_or(|value| kind.asset_references_match(value, &mut check))
    }

    /// Checks a writable asset field against the type resolved by the caller's live catalog.
    /// An empty reference or absent value takes no asset type.
    pub fn preflight_asset(
        self,
        object: &dyn UiReflect,
        path: &str,
        asset_type: Option<&str>,
    ) -> bool {
        let schema = object.schema();
        let Some(kind) = find_kind(&schema, path, path, Some(object)) else {
            return false;
        };
        let leaf = kind.optional_payload();
        let compatible = match self.payload() {
            Some(UiValue::Str(reference)) if !reference.is_empty() => {
                asset_type.is_some_and(|asset_type| leaf.accepts_asset_type(asset_type))
            }
            None | Some(UiValue::Null | UiValue::Str(_)) => {
                asset_type.is_none() && matches!(leaf, FieldKind::Asset { .. })
            }
            _ => false,
        };
        compatible && self.preflight_kind(object, path, kind)
    }

    fn payload(self) -> Option<&'a UiValue> {
        match self {
            Self::SetField(value) => Some(value),
            Self::SetOverride(value) | Self::SetKeyframe(value) | Self::SetKeyframeAt(_, value) => {
                value
            }
            Self::RemoveOptional => None,
        }
    }

    fn preflight_kind(self, object: &dyn UiReflect, path: &str, kind: &FieldKind) -> bool {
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
            Self::SetKeyframeAt(address, value) => {
                object.field_keyframe_at(path, address).is_some()
                    && value.is_none_or(|value| kind.accepts_value(value))
            }
        };
        supported && object.allows_write(path, self)
    }
}

fn find_kind<'a>(
    schema: &'a UiSchema,
    path: &str,
    remaining: &str,
    writable: Option<&dyn UiReflect>,
) -> Option<&'a FieldKind> {
    let (field, tail) = schema
        .fields
        .iter()
        .filter_map(|field| {
            let tail = remaining.strip_prefix(field.path.as_str())?;
            (tail.is_empty() || tail.starts_with(['.', '['])).then_some((field, tail))
        })
        .max_by_key(|(field, _)| field.path.len())?;
    if writable.is_some() && field.read_only {
        return None;
    }
    descend_kind(&field.kind, path, tail, writable)
}

fn descend_kind<'a>(
    kind: &'a FieldKind,
    path: &str,
    tail: &str,
    writable: Option<&dyn UiReflect>,
) -> Option<&'a FieldKind> {
    if writable.is_some_and(|object| {
        object
            .read_only_reason(&path[..path.len() - tail.len()])
            .is_some()
    }) {
        return None;
    }
    if tail.is_empty() {
        return Some(kind);
    }
    match kind {
        FieldKind::Optional(inner) => descend_kind(inner, path, tail, writable),
        FieldKind::Record(schema) => find_kind(schema, path, tail.strip_prefix('.')?, writable),
        FieldKind::List(inner) => {
            let (index, tail) = tail.strip_prefix('[')?.split_once(']')?;
            index.parse::<usize>().ok()?;
            descend_kind(inner, path, tail, writable)
        }
        FieldKind::Map { value, .. } => descend_kind(value, path, map_tail(tail)?, writable),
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
    /// Returns the field schema for this object.
    fn schema(&self) -> Cow<'static, UiSchema>;
    /// Reads the value at a reflected leaf or aggregate path.
    fn get_field(&self, path: &str) -> Option<UiValue>;

    /// Applies a reflected value or returns a structured rejection with the object unchanged.
    /// Implement this method for new adapters. The default calls a legacy boolean setter.
    fn try_set_field(&mut self, path: &str, value: UiValue) -> Result<(), FieldRejection> {
        self.set_field(path, value)
            .then_some(())
            .ok_or_else(|| FieldRejection {
                code: "field.rejected".into(),
                message: format_smolstr!("Write rejected for {path}"),
            })
    }

    /// Legacy implementation hook for boolean setters. A `false` result preserves the object.
    /// Call [`Self::try_set_field`] to write through either kind of adapter.
    fn set_field(&mut self, _path: &str, _value: UiValue) -> bool {
        false
    }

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

    /// Reports animation elsewhere on the timeline when this field has no key at the playhead.
    fn field_is_animated(&self, _path: &str) -> bool {
        false
    }

    /// Restores a keyframe snapshot, or removes the keyframe when `value` is `None`.
    /// Returning `false` leaves the field unchanged.
    fn set_field_keyframe(&mut self, _path: &str, _value: Option<UiValue>) -> bool {
        false
    }

    /// Captures the field's current keyframe location for an edit that may be replayed later.
    fn field_keyframe_address(&self, _path: &str) -> Option<KeyframeAddress> {
        None
    }

    /// Reads the captured location. `Some(None)` is an empty keyframe slot. `None` means
    /// the location is unavailable.
    fn field_keyframe_at(&self, _path: &str, _address: KeyframeAddress) -> Option<Option<UiValue>> {
        None
    }

    /// Writes the captured location. `None` removes the key and `false` leaves it unchanged.
    fn set_field_keyframe_at(
        &mut self,
        _path: &str,
        _address: KeyframeAddress,
        _value: Option<UiValue>,
    ) -> bool {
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

    /// Appends a default list element and reports whether the operation succeeded.
    fn list_push_default(&mut self, _path: &str) -> bool {
        false
    }

    /// Removes the indexed list element and reports whether the operation succeeded.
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
