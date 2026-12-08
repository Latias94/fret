//! Owned authoring contracts, independent of executable tag registration.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    PartPlacement, PortKind, PortPhase, PropSpec, PropType, PropertyCoercion, StyleGroup, TagSpec,
    VirtualSourcePolicy, WireValue,
};
use super::{canonical_json as json, effective};

pub const DESCRIPTOR_SCHEMA: u32 = 1;
pub(crate) const MAX_NAMED_PAYLOAD_FIELDS: usize = 1024;

macro_rules! record {
    ($(pub struct $name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? $(; $private:ident: $private_ty:ty)? })*) => {
        $(#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $field: $ty,)* $(#[serde(skip)] $private: $private_ty)? })*
    };
}

macro_rules! closed_enum {
    ($name:ident { $($variant:ident),+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { $($variant),+ }
    };
}

closed_enum!(BindingMode { Fixed, Read, Write });
closed_enum!(CommitPolicy {
    Change,
    Blur,
    Enter
});
closed_enum!(Placement {
    Root,
    Child,
    Descendant,
    DescendantOf,
    ChildOrChildOf
});
closed_enum!(PropertyEffect {
    A11y,
    Control,
    Hit,
    Identity,
    Layout,
    Match,
    Paint,
    Privacy
});
closed_enum!(OutputOwner { Controller, Core });
closed_enum!(OutputVisibility { Public, Secret });
closed_enum!(OutputUse {
    Value,
    Paint,
    PresenceBit,
    Attribute,
    Semantics,
    Input,
    Layout
});
closed_enum!(PublicCardinality { One, Optional });
closed_enum!(AdapterTopology { Fixed, Bounded });
closed_enum!(PartRole { Primary, Decorator });
closed_enum!(VariantKind { Enum, Tagged });
closed_enum!(SlotMode {
    Fragment,
    Anchor,
    Relay
});
closed_enum!(UniformType {
    Float,
    Vec2,
    Vec3,
    Vec4,
    U32
});
closed_enum!(UniformSemantic { LinearRgba });

record! {
    pub struct TagDescriptor {
        schema: u32, package: String, key: String, contract: u32, behavior: String,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] capabilities: BTreeSet<String>,
        properties: Vec<PropertyDescriptor>,
        #[serde(deserialize_with = "required_nullable")] positional: Option<String>,
        forward_groups: Vec<GroupDescriptor>, variants: Vec<VariantDescriptor>, slots: Vec<SlotDescriptor>,
        ports: Vec<PortDescriptor>, parts: Vec<PartDescriptor>, events: Vec<EventDescriptor>,
        outputs: Vec<OutputDescriptor>, focus: FocusDescriptor,
        #[serde(deserialize_with = "required_nullable")] active_descendant: Option<String>,
        public_parts: Vec<PublicPartDescriptor>, adapters: Vec<AdapterDescriptor>,
        #[serde(deserialize_with = "required_nullable")] reset_contract: Option<ResetDescriptor>,
        material_uniforms: Vec<UniformDescriptor>, types: Vec<TypeDescriptor>,
        assets: Vec<AssetDescriptor>, directives: Vec<DirectiveDescriptor>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] property_coercions: Vec<PropertyCoercionDescriptor>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")] port_domains: Vec<PortDomainDescriptor>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] template_ref_props: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] virtual_source: Option<VirtualSourceDescriptor>;
        canonical_input: CanonicalInput
    }
    pub struct PropertyCoercionDescriptor { property: String, runtime: String, conversion: PropertyCoercion }
    pub struct PortDomainDescriptor {
        port: String,
        #[serde(default, skip_serializing_if = "is_false")] row_key: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] integer_prop: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] nullable_prop: Option<String>,
    }
    pub struct VirtualSourceDescriptor { slot: String, rows: String }
    pub struct PropertyDescriptor {
        key: String, #[serde(rename = "type")] kind: String, nullable: bool,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] modes: BTreeSet<BindingMode>, forward: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] port: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] aliases: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] codec: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")] required: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_value")] default: Option<WireValue>,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] effects: BTreeSet<PropertyEffect>,
    }
    pub struct GroupDescriptor {
        id: String,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] properties: BTreeSet<String>,
    }
    pub struct VariantDescriptor {
        id: String, kind: VariantKind, cases: Vec<VariantCaseDescriptor>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] tag_field: Option<String>,
    }
    pub struct VariantCaseDescriptor {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] payload: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] fields: Option<Vec<NamedPayloadField>>,
    }
    pub struct SlotDescriptor {
        id: String, mode: SlotMode, exports: Vec<SlotExportDescriptor>, required: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] part: Option<String>,
    }
    pub struct SlotExportDescriptor {
        name: String, #[serde(rename = "type")] kind: String, nullable: bool,
    }
    pub struct PortDescriptor {
        id: String, property: String,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] default: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] request: Option<String>,
        phase: PortPhase, commit: Vec<CommitPolicy>,
    }
    pub struct PartDescriptor {
        id: String, role: PartRole, placement: Placement, min: u32,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] parent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] required_when: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] max: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] pair: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] routes: BTreeSet<String>,
    }
    pub struct EventDescriptor { key: String, owner: String, payload: PayloadDescriptor }
    pub struct NamedPayloadField {
        name: String, #[serde(rename = "type")] kind: String, nullable: bool,
    }
    pub struct OutputDescriptor { key: String, source: String, owner: OutputOwner,
        #[serde(rename = "type")] kind: String, visibility: OutputVisibility, #[serde(rename = "use")] usage: OutputUse }
    pub struct FocusDescriptor { owner: String, parked_input: bool }
    pub struct PublicPartDescriptor { key: String, part: String, cardinality: PublicCardinality, #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] style_groups: BTreeSet<String> }
    pub struct AdapterDescriptor {
        id: String, viewport: String, topology: AdapterTopology, dimensions: u32,
        capacity: u32, reset: String, lease: String,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] row_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] cell_type: Option<String>,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] writable_fields: BTreeSet<String>,
    }
    pub struct ResetDescriptor {
        id: String,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] revoke: BTreeSet<String>,
        #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] restore: BTreeSet<String>,
    }
    pub struct UniformDescriptor {
        name: String, #[serde(rename = "type")] kind: UniformType, offset: u32, required: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present")] semantic: Option<UniformSemantic>,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_value")] default: Option<WireValue>,
    }
    pub struct TypeDescriptor { id: String, codec: String, fields: Vec<FieldDescriptor> }
    pub struct FieldDescriptor { key: String, #[serde(rename = "type")] kind: String, nullable: bool, required: bool, writable: bool }
    pub struct AssetDescriptor { id: String, codec: String, #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] capabilities: BTreeSet<String> }
    pub struct DirectiveDescriptor { key: String, payload: String, #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] owners: BTreeSet<String>, #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] capabilities: BTreeSet<String>, #[serde(serialize_with = "serialize_set", deserialize_with = "unique_set")] dependencies: BTreeSet<String> }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum PayloadDescriptor {
    None {},
    Value {
        #[serde(rename = "type")]
        kind: String,
        nullable: bool,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        codec: Option<String>,
    },
    Fields {
        fields: Vec<NamedPayloadField>,
    },
}

fn unique_set<'de, D, T>(deserializer: D) -> Result<BTreeSet<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Serialize + Ord,
{
    let mut previous: Option<String> = None;
    let mut result = BTreeSet::new();
    for value in Vec::<T>::deserialize(deserializer)? {
        let key = json::set_key(&value).map_err(serde::de::Error::custom)?;
        if key.is_empty()
            || previous
                .as_ref()
                .is_some_and(|prev| prev.encode_utf16().cmp(key.encode_utf16()).is_ge())
        {
            return Err(serde::de::Error::custom(
                "set must contain unique, nonempty members in UTF-16 order",
            ));
        }
        result.insert(value);
        previous = Some(key);
    }
    Ok(result)
}

fn serialize_set<S: serde::Serializer, T: Serialize>(
    set: &BTreeSet<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut entries = set
        .iter()
        .map(|value| json::set_key(value).map(|key| (key, value)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(serde::ser::Error::custom)?;
    entries.sort_unstable_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
    serializer.collect_seq(entries.into_iter().map(|(_, value)| value))
}

fn required_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

// Preserve the canonical form of a validated source document while its typed fields
// remain unchanged. Equality of descriptors compares the authoring fields only.
#[derive(Clone, Debug, Default)]
struct CanonicalInput(Option<(String, String)>);

impl PartialEq for CanonicalInput {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for CanonicalInput {}

fn is_false(value: &bool) -> bool {
    !value
}
fn present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<WireValue>, D::Error> {
    WireValue::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid tag descriptor: {0}")]
pub struct DescriptorError(pub String);

fn require(condition: bool, message: impl Into<String>) -> Result<(), DescriptorError> {
    if condition {
        Ok(())
    } else {
        Err(DescriptorError(message.into()))
    }
}

fn unique<'a>(
    names: impl IntoIterator<Item = &'a str>,
    table: &str,
) -> Result<(), DescriptorError> {
    let mut seen = BTreeSet::new();
    for name in names {
        require(
            !name.is_empty() && seen.insert(name),
            format!("duplicate or empty {table} ID `{name}`"),
        )?;
    }
    Ok(())
}

fn valid_kind(kind: &str, descriptor: &TagDescriptor) -> bool {
    valid_kind_at_depth(kind, descriptor, 0)
}

fn valid_kind_at_depth(kind: &str, descriptor: &TagDescriptor, depth: usize) -> bool {
    if depth == 128 {
        return false;
    }
    let kind = kind.strip_suffix('?').unwrap_or(kind);
    let wrapped = |name: &str| {
        kind.strip_prefix(name)
            .and_then(|inner| inner.strip_suffix('>'))
    };
    if let Some(inner) = wrapped("List<")
        .or_else(|| wrapped("VirtualCell<"))
        .or_else(|| wrapped("Map<"))
        .or_else(|| wrapped("Action<"))
    {
        return valid_kind_at_depth(inner, descriptor, depth + 1);
    }
    if let Some(inner) = wrapped("Consensus<") {
        return !inner.ends_with('?') && valid_kind_at_depth(inner, descriptor, depth + 1);
    }
    builtin_kind(kind)
        || descriptor.types.iter().any(|entry| entry.id == kind)
        || descriptor.variants.iter().any(|entry| entry.id == kind)
}

fn builtin_kind(kind: &str) -> bool {
    matches!(
        kind,
        "Null"
            | "Bool"
            | "String"
            | "Int"
            | "I64"
            | "u64"
            | "U64"
            | "Number"
            | "F64"
            | "Any"
            | "Value"
            | "RowKey"
            | "Scalar"
            | "Color"
            | "Length"
            | "Size"
            | "TrackSize"
            | "Duration"
            | "Angle"
            | "Vec2"
            | "Vec3"
            | "Vec4"
            | "Asset"
            | "NodeRef"
            | "Texture"
            | "Material"
            | "Object"
            | "List"
            | "Filter"
            | "Action"
            | "Role"
            | "PartName"
            | "RichText"
    )
}

fn valid_separate_nullable(kind: &str, d: &TagDescriptor) -> bool {
    !kind.ends_with('?') && valid_kind(kind, d)
}

pub(crate) fn is_named_payload_field(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn validate_named_payload_fields(
    fields: &[NamedPayloadField],
    d: &TagDescriptor,
) -> Result<(), DescriptorError> {
    require(
        (1..=MAX_NAMED_PAYLOAD_FIELDS).contains(&fields.len()),
        "named payload field count is out of bounds",
    )?;
    unique(
        fields.iter().map(|field| field.name.as_str()),
        "payload field",
    )?;
    for field in fields {
        require(
            is_named_payload_field(&field.name) && valid_separate_nullable(&field.kind, d),
            format!("invalid named payload field `{}`", field.name),
        )?;
    }
    Ok(())
}

fn valid_codec(codec: &str) -> bool {
    crate::action_wire::WireCodec::named(codec).is_some()
}

fn codec_matches(codec: &str, kind: &str) -> bool {
    use crate::action_wire::WireCodec::*;
    match crate::action_wire::WireCodec::named(codec) {
        Some(MaterialId) => matches!(kind, "Material" | "Int" | "I64"),
        Some(LengthText | LogicalPx) => kind == "Length",
        Some(FilterText) => matches!(kind, "Filter" | "String"),
        None => false,
    }
}

fn valid_capabilities(capabilities: &BTreeSet<String>) -> bool {
    capabilities
        .iter()
        .all(|capability| capability == "routed-input")
}

fn valid_default(p: &PropertyDescriptor, value: &WireValue, d: &TagDescriptor) -> bool {
    value.is_jcs_exact()
        && valid_wire(&p.kind, p.nullable, value, d)
        && (matches!(value, WireValue::Null)
            || p.codec
                .as_deref()
                .is_none_or(|codec| codec_accepts(codec, value)))
}

fn codec_accepts(codec: &str, value: &WireValue) -> bool {
    let Some(codec) = crate::action_wire::WireCodec::named(codec) else {
        return false;
    };
    let value: crate::UiValue = match value {
        WireValue::String(text) => text.as_str().into(),
        WireValue::Number(number) => number
            .signed()
            .map_or_else(|| crate::UiValue::F64(number.get()), crate::UiValue::I64),
        _ => return false,
    };
    codec.decode(&value).is_some()
}

fn valid_wire(kind: &str, nullable: bool, value: &WireValue, d: &TagDescriptor) -> bool {
    use WireValue::{Array, Bool, Null, Number, Object, String};
    let inner = kind.strip_suffix('?');
    if matches!(value, Null) {
        return nullable || inner.is_some() || kind == "Null";
    }
    let kind = inner.unwrap_or(kind);
    let tagged = matches!(value, Object(fields) if fields.contains_key("$u64"));
    let signed = match value {
        Number(number) => number.signed(),
        _ => None,
    };
    match kind {
        "Any" | "Value" => value.valid_tags(),
        "Bool" => matches!(value, Bool(_)),
        "NodeRef" => false,
        "String" | "Asset" | "Filter" | "Action" | "Role" | "PartName" | "RichText" => {
            matches!(value, String(_))
        }
        "Int" | "I64" => signed.is_some(),
        "u64" | "U64" => value.unsigned().is_some(),
        "RowKey" => value.unsigned().is_some() || signed.is_some() || matches!(value, String(_)),
        "Number" | "F64" => matches!(value, Number(_)),
        "Scalar" => matches!(value, Number(_)),
        "Length" | "Size" => valid_length_wire(value, kind == "Size"),
        "TrackSize" => {
            valid_length_wire(value, true)
                || matches!(value, String(text) if crate::expr::valid_track_text(text))
        }
        "Duration" => match value {
            Number(number) => number.get() >= 0.0,
            String(text) => {
                matches!(literal_unit(text), Some(crate::UiValue::F64(ms)) if ms >= 0.0)
            }
            _ => false,
        },
        "Angle" => matches!(value, Number(_)),
        "Color" => match value {
            String(text) => matches!(literal_unit(text), Some(crate::UiValue::Color(_))),
            _ => finite_vector(value, 4),
        },
        "Material" | "Texture" => signed.is_some_and(|number| u32::try_from(number).is_ok()),
        "Vec2" | "Vec3" | "Vec4" => finite_vector(value, usize::from(kind.as_bytes()[3] - b'0')),
        "List" => matches!(value, Array(_)) && value.valid_tags(),
        "Object" => !tagged && matches!(value, Object(_)) && value.valid_tags(),
        _ if kind.starts_with("List<") && kind.ends_with('>') => {
            let element = &kind[5..kind.len() - 1];
            matches!(value, Array(values) if values.iter().all(|value| valid_wire(element, false, value, d)))
        }
        _ if kind.starts_with("Map<") && kind.ends_with('>') => {
            let element = &kind[4..kind.len() - 1];
            matches!(value, Object(fields) if fields.values().all(|value| valid_wire(element, false, value, d)))
        }
        _ if kind.starts_with("Consensus<") && kind.ends_with('>') => match value {
            String(case) => matches!(case.as_str(), "SameNull" | "Mixed"),
            Object(fields) if fields.len() == 1 => {
                fields.get("Same").is_some_and(|value| {
                    !matches!(value, Null) && valid_wire(&kind[10..kind.len() - 1], false, value, d)
                }) || matches!(fields.get("Unavailable"), Some(String(_)))
            }
            _ => false,
        },
        _ => {
            if let Some(record) = d.types.iter().find(|entry| entry.id == kind) {
                return matches!(value, Object(fields) if !tagged && record_accepts(record, fields, d));
            }
            d.variants
                .iter()
                .find(|entry| entry.id == kind)
                .is_some_and(|variant| variant_accepts(variant, value, d))
        }
    }
}

fn record_accepts(
    record: &TypeDescriptor,
    fields: &BTreeMap<String, WireValue>,
    d: &TagDescriptor,
) -> bool {
    record.fields.iter().all(|field| {
        fields.get(&field.key).map_or(!field.required, |value| {
            valid_wire(&field.kind, field.nullable, value, d)
        })
    }) && fields
        .keys()
        .all(|key| record.fields.iter().any(|field| &field.key == key))
}

fn variant_accepts(variant: &VariantDescriptor, value: &WireValue, d: &TagDescriptor) -> bool {
    match (variant.kind, value) {
        (VariantKind::Enum, WireValue::String(name)) => variant
            .cases
            .iter()
            .any(|case| &case.name == name && case.payload.is_none() && case.fields.is_none()),
        (VariantKind::Enum, WireValue::Object(fields)) if fields.len() == 1 => {
            let Some((name, value)) = fields.first_key_value() else {
                return false;
            };
            variant
                .cases
                .iter()
                .find(|case| &case.name == name)
                .is_some_and(|case| match (&case.payload, &case.fields) {
                    (Some(kind), None) => valid_wire(kind, false, value, d),
                    (None, Some(fields)) => named_variant_accepts(fields, value, d),
                    _ => false,
                })
        }
        (VariantKind::Tagged, WireValue::Object(fields)) => {
            let Some(tag) = &variant.tag_field else {
                return false;
            };
            let Some(WireValue::String(name)) = fields.get(tag) else {
                return false;
            };
            variant
                .cases
                .iter()
                .find(|case| &case.name == name)
                .and_then(|case| case.payload.as_deref())
                .and_then(|kind| d.types.iter().find(|record| record.id == kind))
                .is_some_and(|record| record_accepts(record, fields, d))
        }
        _ => false,
    }
}

fn named_variant_accepts(
    fields: &[NamedPayloadField],
    value: &WireValue,
    d: &TagDescriptor,
) -> bool {
    let WireValue::Object(wrapper) = value else {
        return false;
    };
    let Some(WireValue::Object(values)) = wrapper.get("fields") else {
        return false;
    };
    wrapper.len() == 1
        && values.len() == fields.len()
        && fields.iter().all(|field| {
            values
                .get(&field.name)
                .is_some_and(|value| valid_wire(&field.kind, field.nullable, value, d))
        })
}

fn literal_unit(text: &str) -> Option<crate::UiValue> {
    crate::blueprint::literal_string(text).flatten()
}

fn valid_length_wire(value: &WireValue, auto: bool) -> bool {
    match value {
        WireValue::Number(_) => finite_f32(value),
        WireValue::String(text) => crate::action_wire::WireCodec::LengthText
            .decode(&crate::UiValue::from(text.as_str()))
            .is_some_and(|value| crate::value::valid_layout_length(&value, auto)),
        _ => false,
    }
}

fn finite_vector(value: &WireValue, length: usize) -> bool {
    matches!(value, WireValue::Array(values) if values.len() == length && values.iter().all(finite_f32))
}

fn finite_f32(value: &WireValue) -> bool {
    matches!(value, WireValue::Number(number) if (number.get() as f32).is_finite())
}

pub fn validate_descriptor(descriptor: &TagDescriptor) -> Result<(), DescriptorError> {
    let d = descriptor;
    require(
        valid_capabilities(&d.capabilities),
        "unknown descriptor capability",
    )?;
    require(d.schema == DESCRIPTOR_SCHEMA, "unknown descriptor schema")?;
    require(
        !d.package.is_empty() && !d.key.is_empty() && !d.behavior.is_empty(),
        "empty registration ID",
    )?;
    unique(
        d.properties.iter().flat_map(|p| {
            std::iter::once(p.key.as_str()).chain(p.aliases.iter().map(String::as_str))
        }),
        "property or alias",
    )?;
    unique(d.ports.iter().map(|p| p.id.as_str()), "port")?;
    unique(d.parts.iter().map(|p| p.id.as_str()), "part")?;
    unique(d.events.iter().map(|p| p.key.as_str()), "event")?;
    unique(d.outputs.iter().map(|p| p.key.as_str()), "output")?;
    unique(d.public_parts.iter().map(|p| p.key.as_str()), "public part")?;
    unique(d.adapters.iter().map(|p| p.id.as_str()), "adapter")?;
    unique(d.assets.iter().map(|p| p.id.as_str()), "asset")?;
    unique(d.directives.iter().map(|p| p.key.as_str()), "directive")?;
    let properties = d.effective_properties();
    let property = |key: &str| properties.iter().find(|p| p.key == key);
    let declared_keys = d
        .properties
        .iter()
        .map(|p| p.key.as_str())
        .collect::<BTreeSet<_>>();
    let mut claimed = BTreeSet::new();
    for p in &properties {
        require(
            !effective::is_reserved_property(&p.key)
                && super::canonical_property(&d.key, &p.key) == p.key,
            "noncanonical property ID",
        )?;
        require(
            claimed.insert(p.key.as_str()),
            "duplicate effective property",
        )?;
        for alias in &p.aliases {
            require(
                !effective::is_reserved_property(alias) && claimed.insert(alias.as_str()),
                "colliding effective property alias",
            )?;
            let normalized = super::canonical_property(&d.key, alias);
            require(
                normalized == alias || normalized == p.key,
                "conflicting normalized property alias",
            )?;
        }
        if declared_keys.contains(p.key.as_str())
            && let Some(general) = effective::shared_kind(&d.key, &p.key)
        {
            require(
                shared_definition_matches(d, p, general),
                format!("conflicting shared property `{}`", p.key),
            )?;
        }
    }
    unique(
        d.property_coercions
            .iter()
            .map(|spec| spec.property.as_str()),
        "property coercion",
    )?;
    unique(
        d.port_domains.iter().map(|spec| spec.port.as_str()),
        "port domain",
    )?;
    for spec in &d.property_coercions {
        require(
            property(&spec.property)
                .is_some_and(|p| p.kind == spec.conversion.source_type() && p.port.is_none())
                && property(&spec.runtime).is_some_and(|p| {
                    (p.kind == "Number" || spec.runtime == spec.property) && p.port.is_none()
                }),
            "invalid property coercion",
        )?;
    }
    for spec in &d.port_domains {
        let port = d.ports.iter().find(|port| port.id == spec.port);
        require(
            port.and_then(|port| property(&port.property))
                .is_some_and(|p| {
                    (!spec.row_key || p.kind == "RowKey")
                        && (spec.integer_prop.is_none() || p.kind == "Number")
                        && [spec.integer_prop.as_deref(), spec.nullable_prop.as_deref()]
                            .into_iter()
                            .flatten()
                            .all(|flag| {
                                property(flag).is_some_and(|p| p.kind == "Bool" && !p.nullable)
                            })
                }),
            "invalid port write domain",
        )?;
    }
    require(
        d.template_ref_props
            .iter()
            .all(|key| property(key).is_some_and(|p| p.kind == "String")),
        "invalid template-reference property",
    )?;
    if let Some(source) = &d.virtual_source {
        require(
            !source.slot.is_empty() && !source.rows.is_empty() && !d.adapters.is_empty(),
            "invalid virtual source policy",
        )?;
    }
    if let Some(positional) = &d.positional {
        require(
            property(positional).is_some_and(|p| {
                p.modes.contains(&BindingMode::Fixed) || p.modes.contains(&BindingMode::Read)
            }),
            "invalid positional property",
        )?;
    }
    unique(
        d.forward_groups.iter().map(|group| group.id.as_str()),
        "forward group",
    )?;
    for group in &d.forward_groups {
        let style = StyleGroup::named(&group.id).filter(|style| style.id() == group.id);
        require(
            style.is_some_and(|style| {
                group.properties.iter().all(|key| {
                    property(key).is_some_and(|p| p.forward && style.allows(key, &p.effects))
                })
            }),
            "invalid property or effect in forward group",
        )?;
    }
    let part = |id: &str| id == "root" || d.parts.iter().any(|p| p.id == id);
    for p in &d.properties {
        require(
            valid_separate_nullable(&p.kind, d)
                && !p.modes.is_empty()
                && p.codec
                    .as_deref()
                    .is_none_or(|codec| codec_matches(codec, &p.kind))
                && p.default
                    .as_ref()
                    .is_none_or(|value| valid_default(p, value, d)),
            format!("invalid property `{}`", p.key),
        )?;
        if let Some(id) = &p.port {
            require(
                d.ports
                    .iter()
                    .any(|port| port.id == *id && port.property == p.key),
                format!("dangling property port `{id}`"),
            )?;
        }
        require(
            !p.modes.contains(&BindingMode::Write) || p.port.is_some(),
            format!("writable property `{}` has no port", p.key),
        )?;
    }
    require(
        d.ports
            .iter()
            .filter(|port| port.phase == PortPhase::Presence)
            .count()
            <= 1,
        "multiple presence ports",
    )?;
    for port in &d.ports {
        let p = property(&port.property)
            .ok_or_else(|| DescriptorError(format!("missing property `{}`", port.property)))?;
        require(
            p.port.as_ref() == Some(&port.id),
            format!("missing port backreference `{}`", port.id),
        )?;
        require(
            port.phase != PortPhase::Presence || p.kind == "Bool" && !p.nullable,
            "presence requires nonnullable Bool",
        )?;
        if let Some(default) = &port.default {
            require(
                property(default).is_some_and(|other| {
                    other.key != p.key
                        && other.kind == p.kind
                        && other.nullable == p.nullable
                        && other.codec == p.codec
                        && other.port.is_none()
                        && other.modes.contains(&BindingMode::Fixed)
                }),
                format!("invalid default property `{default}`"),
            )?;
        }
        let writable = p.modes.contains(&BindingMode::Write);
        require(
            !writable || port.request.is_some() && !port.commit.is_empty(),
            "writable port requires request and commit policies",
        )?;
        require(
            port.commit.iter().collect::<BTreeSet<_>>().len() == port.commit.len(),
            "duplicate commit policy",
        )?;
        if let Some(request) = &port.request {
            require(d.events.iter().any(|event| event.key == *request && matches!(&event.payload, PayloadDescriptor::Value { kind, nullable, codec } if kind == &p.kind && *nullable == p.nullable && codec == &p.codec)), format!("invalid request event `{request}`"))?;
        }
    }
    require(
        d.parts
            .iter()
            .filter(|part| part.placement == Placement::Root)
            .count()
            <= 1,
        "multiple root part declarations",
    )?;
    for p in &d.parts {
        require(
            p.routes.iter().all(|route| !route.is_empty()),
            "empty part route ID",
        )?;
        require(
            (p.id != "root" || p.placement == Placement::Root)
                && (p.placement != Placement::Root
                    || p.min <= 1 && p.max.is_some_and(|max| max <= 1)),
            "invalid root part",
        )?;
        require(
            p.max.is_none_or(|max| max >= p.min),
            "invalid part cardinality",
        )?;
        require(
            match p.placement {
                Placement::DescendantOf | Placement::ChildOrChildOf => p
                    .parent
                    .as_deref()
                    .is_some_and(|parent| parent != p.id && part(parent)),
                _ => p.parent.is_none(),
            } && p
                .required_when
                .as_deref()
                .is_none_or(|key| key != p.id && part(key)),
            "invalid part placement or condition",
        )?;
        for follow_parent in [true, false] {
            let mut chain = BTreeSet::new();
            let mut current = Some(p);
            while let Some(next) = current {
                require(
                    chain.insert(next.id.as_str()),
                    "part placement or condition cycle",
                )?;
                let reference = if follow_parent {
                    &next.parent
                } else {
                    &next.required_when
                };
                current = reference
                    .as_ref()
                    .and_then(|id| d.parts.iter().find(|candidate| &candidate.id == id));
            }
        }
        if let Some(key) = &p.key {
            require(
                property(key).is_some_and(|p| {
                    !p.nullable
                        && matches!(
                            p.kind.as_str(),
                            "RowKey" | "String" | "Int" | "I64" | "u64" | "U64"
                        )
                }),
                format!("invalid part key `{key}`"),
            )?;
        }
        if let Some(pair) = &p.pair {
            require(
                p.key.is_some()
                    && pair != &p.id
                    && d.parts.iter().any(|other| {
                        other.id == *pair
                            && other.key == p.key
                            && other.pair.as_ref() == Some(&p.id)
                    }),
                format!("invalid part pair `{pair}`"),
            )?;
        }
    }
    require(
        part(&d.focus.owner) && d.active_descendant.as_deref().is_none_or(part),
        "dangling focus part",
    )?;
    unique(d.slots.iter().map(|slot| slot.id.as_str()), "slot")?;
    for slot in &d.slots {
        unique(
            slot.exports.iter().map(|export| export.name.as_str()),
            "slot export",
        )?;
        require(
            match slot.mode {
                SlotMode::Anchor => slot
                    .part
                    .as_deref()
                    .is_none_or(|id| id != "root" && part(id)),
                SlotMode::Fragment | SlotMode::Relay => slot.part.is_none(),
            },
            "invalid slot part",
        )?;
        require(
            slot.exports.iter().all(|export| {
                !matches!(export.name.as_str(), "anchor" | "relay" | "handle" | "part")
                    && valid_separate_nullable(&export.kind, d)
            }),
            "invalid slot export",
        )?;
    }
    for event in &d.events {
        require(
            fret_syntax::is_value_name(&event.key),
            format!("invalid event key `{}`: expected snake_case", event.key),
        )?;
        require(part(&event.owner), "dangling event owner")?;
        match &event.payload {
            PayloadDescriptor::None {} => {}
            PayloadDescriptor::Value { kind, codec, .. } => require(
                valid_separate_nullable(kind, d)
                    && codec
                        .as_deref()
                        .is_none_or(|codec| codec_matches(codec, kind)),
                "invalid event payload",
            )?,
            PayloadDescriptor::Fields { fields } => validate_named_payload_fields(fields, d)?,
        }
    }
    for output in &d.outputs {
        require(
            part(&output.source)
                && valid_kind(&output.kind, d)
                && (output.usage != OutputUse::PresenceBit || output.kind == "Bool"),
            "invalid output source or type",
        )?;
    }
    for public in &d.public_parts {
        require(
            public.part == "root"
                || d.parts.iter().any(|part| {
                    part.id == public.part
                        && part.max == Some(1)
                        && (public.cardinality == PublicCardinality::Optional
                            || part.min == 1 && part.required_when.is_none())
                }),
            "invalid public part cardinality",
        )?;
        require(
            public
                .style_groups
                .iter()
                .all(|group| matches!(group.as_str(), "paint" | "typography" | "motion")),
            "invalid public part style group",
        )?;
    }
    if let Some(reset) = &d.reset_contract {
        require(
            !reset.id.is_empty()
                && reset
                    .revoke
                    .iter()
                    .chain(&reset.restore)
                    .all(|key| !key.is_empty()),
            "empty reset contract member",
        )?;
    }
    for adapter in &d.adapters {
        require(
            part(&adapter.viewport)
                && adapter.capacity > 0
                && !adapter.reset.is_empty()
                && !adapter.lease.is_empty()
                && match adapter.dimensions {
                    1 => {
                        adapter
                            .row_type
                            .as_deref()
                            .is_some_and(|kind| valid_kind(kind, d))
                            && adapter.cell_type.is_none()
                    }
                    2 => {
                        adapter
                            .cell_type
                            .as_deref()
                            .is_some_and(|kind| valid_kind(kind, d))
                            && adapter.row_type.is_none()
                    }
                    _ => false,
                },
            "invalid adapter",
        )?;
        if !adapter.writable_fields.is_empty() {
            let row = adapter.row_type.as_ref().or(adapter.cell_type.as_ref());
            require(
                d.types
                    .iter()
                    .find(|ty| Some(&ty.id) == row)
                    .is_some_and(|ty| {
                        adapter.writable_fields.iter().all(|key| {
                            ty.fields
                                .iter()
                                .any(|field| &field.key == key && field.writable)
                        })
                    }),
                "invalid writable adapter field",
            )?;
        }
    }
    unique(
        d.types
            .iter()
            .map(|ty| ty.id.as_str())
            .chain(d.variants.iter().map(|variant| variant.id.as_str())),
        "linked type",
    )?;
    for variant in &d.variants {
        require(
            !builtin_kind(&variant.id) && !variant.cases.is_empty(),
            "invalid variant ID or empty cases",
        )?;
        unique(
            variant.cases.iter().map(|case| case.name.as_str()),
            "variant case",
        )?;
        match variant.kind {
            VariantKind::Enum => {
                require(variant.tag_field.is_none(), "invalid enum contract")?;
                for case in &variant.cases {
                    match (&case.payload, &case.fields) {
                        (None, None) => {}
                        (Some(kind), None) => require(valid_kind(kind, d), "invalid enum type")?,
                        (None, Some(fields)) => validate_named_payload_fields(fields, d)?,
                        (Some(_), Some(_)) => {
                            return Err(DescriptorError("enum case has two payload shapes".into()));
                        }
                    }
                }
            }
            VariantKind::Tagged => {
                let tag = variant
                    .tag_field
                    .as_deref()
                    .filter(|tag| !tag.is_empty())
                    .ok_or_else(|| {
                        DescriptorError("tagged type requires a discriminant field".into())
                    })?;
                let mut records = BTreeSet::new();
                for case in &variant.cases {
                    let record = case
                        .payload
                        .as_deref()
                        .and_then(|kind| d.types.iter().find(|ty| ty.id == kind));
                    require(
                        case.fields.is_none()
                            && record.is_some_and(|record| {
                                records.insert(&record.id)
                                    && record.fields.iter().any(|field| {
                                        field.key == tag
                                            && field.kind == "String"
                                            && field.required
                                            && !field.nullable
                                            && !field.writable
                                    })
                            }),
                        "invalid tagged record discriminant or case schema",
                    )?;
                }
            }
        }
    }
    for ty in &d.types {
        require(
            !builtin_kind(&ty.id)
                && (ty.codec == "record" || valid_codec(&ty.codec))
                && ty
                    .fields
                    .iter()
                    .all(|field| valid_separate_nullable(&field.kind, d)),
            "invalid record codec or field type",
        )?;
        unique(
            ty.fields.iter().map(|field| field.key.as_str()),
            "record field",
        )?;
    }
    crate::lowering::types::validate_descriptor_types(d)
        .map_err(|error| DescriptorError(error.message))?;
    validate_uniforms(&d.material_uniforms)?;
    for asset in &d.assets {
        require(
            valid_codec(&asset.codec) && valid_capabilities(&asset.capabilities),
            "invalid asset codec or capability",
        )?;
    }
    for directive in &d.directives {
        require(
            valid_capabilities(&directive.capabilities) && valid_kind(&directive.payload, d),
            "invalid directive payload or capability",
        )?;
    }
    Ok(())
}

fn shared_definition_matches(d: &TagDescriptor, p: &PropertyDescriptor, common: PropType) -> bool {
    let kind_matches = p.kind == property_kind(common)
        || matches!(p.kind.as_str(), "Size" | "List<TrackSize>")
            && effective::lowering_type(&d.key, &p.key) == Some(p.kind.as_str())
        || match (p.key.as_str(), &d.key[..]) {
            ("value", _) if p.port.is_some() => true,
            ("item-key", _) => p.kind == "RowKey",
            ("id", "render-slot" | "render_slot") => p.kind == "Int",

            _ => false,
        };
    let baseline = effective::property_effects(&d.key, &p.key).0;
    kind_matches
        && (baseline == [PropertyEffect::Control]
            || baseline.iter().all(|effect| p.effects.contains(effect)))
}

fn validate_uniforms(uniforms: &[UniformDescriptor]) -> Result<(), DescriptorError> {
    unique(
        uniforms.iter().map(|uniform| uniform.name.as_str()),
        "uniform",
    )?;
    let mut occupied = 0_u64;
    for uniform in uniforms {
        let (alignment, size) = match uniform.kind {
            UniformType::Float | UniformType::U32 => (4, 4),
            UniformType::Vec2 => (8, 8),
            UniformType::Vec3 => (16, 12),
            UniformType::Vec4 => (16, 16),
        };
        require(
            uniform.offset.is_multiple_of(alignment) && uniform.offset <= 64 - size,
            "invalid material uniform layout",
        )?;
        let mask = ((1_u64 << size) - 1) << uniform.offset;
        require(occupied & mask == 0, "overlapping material uniforms")?;
        occupied |= mask;
        require(
            uniform.semantic.is_none() || uniform.kind == UniformType::Vec4,
            "linear-rgba requires vec4",
        )?;
        require(uniform.default.as_ref().is_none_or(|value| {
            value.is_jcs_exact() && match uniform.kind {
                UniformType::Float => finite_f32(value),
                UniformType::Vec2 => finite_vector(value, 2),
                UniformType::Vec3 => finite_vector(value, 3),
                UniformType::Vec4 => finite_vector(value, 4),
                UniformType::U32 => matches!(value, WireValue::Number(number) if number.signed().is_some_and(|value| u32::try_from(value).is_ok())),
            }
        }), "invalid material uniform default")?;
    }
    Ok(())
}

impl AdapterDescriptor {
    /// Checks a candidate two-axis reservation, including both frozen bands.
    pub fn admit_axes(&self, rows: u32, cols: u32, frozen_rows: u32, frozen_cols: u32) -> bool {
        self.dimensions == 2
            && rows > 0
            && cols > 0
            && frozen_rows <= rows
            && frozen_cols <= cols
            && rows
                .checked_mul(cols)
                .is_some_and(|cells| cells <= self.capacity)
    }
}

impl TagDescriptor {
    pub fn from_json(source: &str) -> Result<Self, DescriptorError> {
        Self::from_json_value(json::parse_descriptor_json(source).map_err(json_error)?)
    }

    fn from_json_value(value: json::JsonValue) -> Result<Self, DescriptorError> {
        let mut descriptor = Self::deserialize(value.clone()).map_err(json_error)?;
        validate_descriptor(&descriptor)?;
        let canonical = json::try_to_string(&value).map_err(json_error)?;
        let decoded =
            Self::deserialize(json::parse_descriptor_json(&canonical).map_err(json_error)?)
                .map_err(json_error)?;
        validate_descriptor(&decoded)?;
        require(
            descriptor == decoded,
            "typed descriptor changes under JCS canonicalization",
        )?;
        let projection = json::to_string(&descriptor);
        if canonical != projection {
            descriptor.canonical_input = CanonicalInput(Some((canonical, projection)));
        }
        Ok(descriptor)
    }

    /// Canonical UTF-8 JSON with object keys sorted by UTF-16 code units.
    pub fn canonical_json(&self) -> String {
        let current = json::to_string(self);
        match &self.canonical_input.0 {
            Some((original, projection)) if projection == &current => original.clone(),
            _ => current,
        }
    }

    pub fn digest(&self) -> String {
        super::sha256::digest(self.canonical_json().as_bytes())
    }

    /// Resolves property aliases against the merged common and tag-local slots.
    pub fn effective_property(&self, name: &str) -> Option<Cow<'_, PropertyDescriptor>> {
        if effective::is_reserved_property(name) {
            return None;
        }
        let canonical = super::canonical_property(&self.key, name);
        self.properties
            .iter()
            .find(|property| property.key == canonical || property.aliases.contains(name))
            .map(Cow::Borrowed)
            .or_else(|| {
                effective::common_properties(&self.key)
                    .find(|property| property.name == canonical)
                    .map(|property| Cow::Owned(project_property(&self.key, property)))
            })
    }

    pub fn effective_properties(&self) -> Vec<Cow<'_, PropertyDescriptor>> {
        let keys = self
            .properties
            .iter()
            .map(|property| property.key.as_str())
            .collect::<BTreeSet<_>>();
        self.properties
            .iter()
            .map(Cow::Borrowed)
            .chain(
                effective::common_properties(&self.key)
                    .filter(|property| !keys.contains(property.name))
                    .map(|property| Cow::Owned(project_property(&self.key, property))),
            )
            .collect()
    }

    pub fn allows_forward(&self, name: &str, group: StyleGroup, mode: BindingMode) -> bool {
        self.effective_property(name).is_some_and(|property| {
            property.forward
                && property.modes.contains(&mode)
                && group.allows(&property.key, &property.effects)
                && self
                    .forward_groups
                    .iter()
                    .any(|grant| grant.id == group.id() && grant.properties.contains(&property.key))
        })
    }

    pub fn part(&self, id: &str) -> Option<&PartDescriptor> {
        self.parts.iter().find(|part| part.id == id)
    }

    pub fn value_output(&self, name: &str) -> Option<&OutputDescriptor> {
        self.outputs.iter().find(|output| {
            output.key == name
                && output.usage == OutputUse::Value
                && output.visibility == OutputVisibility::Public
        })
    }
}

fn json_error(error: json::Error) -> DescriptorError {
    DescriptorError(error.to_string())
}

/// Validated registrations and their immutable authoring digests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescriptorCatalog {
    tags: BTreeMap<(String, String), TagDescriptor>,
}
impl Serialize for DescriptorCatalog {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.tags.values())
    }
}
impl<'de> Deserialize<'de> for DescriptorCatalog {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut catalog = Self::default();
        for descriptor in Vec::<TagDescriptor>::deserialize(deserializer)? {
            catalog
                .register(descriptor)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(catalog)
    }
}

impl DescriptorCatalog {
    pub fn from_json(source: &str) -> Result<Self, DescriptorError> {
        let json::JsonValue::Array(values) =
            json::parse_descriptor_json(source).map_err(json_error)?
        else {
            return Err(DescriptorError(
                "descriptor catalog must be a JSON array".into(),
            ));
        };
        let mut catalog = Self::default();
        for value in values {
            catalog.register(TagDescriptor::from_json_value(value)?)?;
        }
        Ok(catalog)
    }
    pub fn register(&mut self, descriptor: TagDescriptor) -> Result<(), DescriptorError> {
        validate_descriptor(&descriptor)?;
        let id = (descriptor.package.clone(), descriptor.key.clone());
        require(
            !self.tags.contains_key(&id),
            format!("duplicate tag {}::{}", id.0, id.1),
        )?;
        self.tags.insert(id, descriptor);
        Ok(())
    }
    pub fn get(&self, package: &str, key: &str) -> Option<&TagDescriptor> {
        self.tags.get(&(package.into(), key.into()))
    }
    pub fn iter(&self) -> impl Iterator<Item = &TagDescriptor> {
        self.tags.values()
    }
    /// Validates the authoring contract exported by a runtime registration against its lock.
    pub fn validate_runtime(
        &self,
        registration: &TagSpec,
        package: &str,
    ) -> Result<(), DescriptorError> {
        let actual = registration
            .authoring_descriptor()
            .ok_or_else(|| DescriptorError("runtime tag has no independent descriptor".into()))?;
        validate_descriptor(&actual)?;
        require(
            actual.package == package && actual.key == registration.tag,
            "runtime tag identity mismatch",
        )?;
        let projected = registration.descriptor(package, actual.contract, &actual.behavior);
        require(
            actual.property_coercions == projected.property_coercions
                && actual.port_domains == projected.port_domains
                && actual.template_ref_props == projected.template_ref_props
                && actual.virtual_source == projected.virtual_source,
            "runtime tag metadata mismatch",
        )?;
        require(
            actual.parts == projected.parts,
            "runtime part contract mismatch",
        )?;
        require(
            projected.ports.iter().all(|projected| {
                actual.ports.iter().any(|actual| {
                    actual.property == projected.property
                        && actual.default == projected.default
                        && actual.request == projected.request
                        && actual.phase == projected.phase
                        && actual.commit == projected.commit
                })
            }),
            "runtime port contract mismatch",
        )?;
        for port in &actual.ports {
            let property = |descriptor: &TagDescriptor| {
                descriptor
                    .properties
                    .iter()
                    .position(|prop| prop.key == port.property)
            };
            let compatible = property(&actual)
                .zip(property(&projected))
                .is_some_and(|(a, p)| {
                    let authored = &actual.properties[a];
                    let runtime = &projected.properties[p];
                    if runtime.port.is_some() {
                        return authored.kind == runtime.kind
                            && authored.nullable == runtime.nullable
                            && authored.modes == runtime.modes;
                    }
                    // A descriptor can expose an ordinary runtime property as a read-only input.
                    let wire_kind =
                        if authored.kind.starts_with("Action<") || authored.kind == "Action" {
                            "String"
                        } else if actual
                            .types
                            .iter()
                            .any(|ty| ty.id == authored.kind && ty.codec == "record")
                        {
                            "Object"
                        } else {
                            &authored.kind
                        };
                    port.phase == PortPhase::Value
                        && port.default.is_none()
                        && port.request.is_none()
                        && port.commit.is_empty()
                        && !authored.modes.contains(&BindingMode::Write)
                        && authored.modes.is_subset(&runtime.modes)
                        && (!authored.nullable || runtime.nullable)
                        && (runtime.kind == wire_kind || runtime.kind == "Value")
                });
            require(compatible, "runtime port property contract mismatch")?;
        }
        self.validate_behavior(package, registration.tag, &actual.digest())
    }

    pub fn validate_behavior(
        &self,
        package: &str,
        key: &str,
        digest: &str,
    ) -> Result<(), DescriptorError> {
        require(
            self.get(package, key).is_some_and(|d| d.digest() == digest),
            "runtime behavior descriptor digest mismatch",
        )
    }
}

fn property_kind(kind: PropType) -> String {
    use crate::ValueKind;
    match kind {
        PropType::Any => "Value".into(),
        PropType::Scalar | PropType::Value(ValueKind::F64) => "Number".into(),
        PropType::Value(ValueKind::I64) => "Int".into(),
        PropType::Value(ValueKind::U64) => "u64".into(),
        PropType::Value(ValueKind::List) => "List<Value?>".into(),
        PropType::Value(ValueKind::Str) | PropType::Text | PropType::Enum(_) => "String".into(),
        PropType::Value(kind) => format!("{kind:?}"),
        kind => format!("{kind:?}"),
    }
}

fn project_property(tag: &str, prop: PropSpec) -> PropertyDescriptor {
    let (effects, groups) = effective::property_effects(tag, prop.name);
    let source_type = effective::lowering_type(tag, prop.name)
        .filter(|ty| matches!(*ty, "Size" | "List<TrackSize>"));
    let nullable = matches!(prop.kind, PropType::Any);
    let kind = source_type
        .map(str::to_owned)
        .unwrap_or_else(|| property_kind(prop.kind));
    PropertyDescriptor {
        key: prop.name.into(),
        kind,
        nullable,
        modes: [BindingMode::Fixed, BindingMode::Read].into(),
        forward: !groups.is_empty(),
        port: None,
        aliases: super::property_aliases(tag, prop.name)
            .chain(
                ["columns", "rows"]
                    .into_iter()
                    .filter(|alias| effective::grid_track_property(tag, alias) == Some(prop.name)),
            )
            .map(str::to_owned)
            .collect(),
        codec: None,
        required: prop.required,
        default: None,
        effects: effects.iter().copied().collect(),
    }
}

impl TagSpec {
    /// Projects the effective authoring contract from a host registration.
    pub fn descriptor(&self, package: &str, contract: u32, behavior: &str) -> TagDescriptor {
        let mut properties = self
            .properties()
            .filter(|p| !effective::is_reserved_property(p.name))
            .map(|p| project_property(self.tag, p))
            .collect::<Vec<_>>();
        let locals = properties
            .iter()
            .map(|p| p.key.clone())
            .collect::<BTreeSet<_>>();
        properties.extend(
            effective::common_properties(self.tag)
                .filter(|p| !locals.contains(p.name))
                .map(|p| project_property(self.tag, p)),
        );
        for coercion in self.property_coercions {
            let mut property = project_property(
                self.tag,
                PropSpec::new(coercion.property, coercion.conversion.source_kind()),
            );
            property.kind = coercion.conversion.source_type().into();
            if coercion.conversion == PropertyCoercion::LengthPxToF64 {
                property.codec = Some("logical-px".into());
            }
            if let Some(existing) = properties
                .iter_mut()
                .find(|prop| prop.key == coercion.property)
            {
                property.required = existing.required;
                *existing = property;
            } else {
                properties.push(property);
            }
        }
        for port in self.ports() {
            if let Some(domain) = self.port_domain(port.name) {
                for property in properties.iter_mut().filter(|property| {
                    property.key == port.name || port.default_prop == Some(property.key.as_str())
                }) {
                    if domain.row_key {
                        property.kind = "RowKey".into();
                        property.nullable = false;
                    }
                    if domain.nullable_prop.is_some() {
                        property.nullable = true;
                    }
                }
            }
        }
        let metadata = self.control_metadata();
        if !metadata.keyed_parts.is_empty()
            && let Some(index) = properties.iter().position(|p| p.key == "item-key")
        {
            properties[index] = PropertyDescriptor {
                key: "item-key".into(),
                kind: "RowKey".into(),
                nullable: false,
                modes: [BindingMode::Fixed, BindingMode::Read].into(),
                forward: false,
                port: None,
                aliases: BTreeSet::new(),
                codec: None,
                required: false,
                default: None,
                effects: [PropertyEffect::Identity].into(),
            };
        }
        let mut events: Vec<_> = self
            .ports()
            .iter()
            .filter(|p| p.kind == PortKind::Action)
            .map(|p| EventDescriptor {
                key: p.name.into(),
                owner: "root".into(),
                payload: self.event_payload_kind(p.name).map_or(
                    PayloadDescriptor::None {},
                    |kind| PayloadDescriptor::Value {
                        kind: kind.strip_suffix('?').unwrap_or(kind).into(),
                        nullable: kind.ends_with('?'),
                        codec: None,
                    },
                ),
            })
            .collect();
        for &(name, kind) in self.value_events() {
            if events.iter().all(|event| event.key != name) {
                events.push(EventDescriptor {
                    key: name.into(),
                    owner: "root".into(),
                    payload: PayloadDescriptor::Value {
                        kind: kind.strip_suffix('?').unwrap_or(kind).into(),
                        nullable: kind.ends_with('?'),
                        codec: None,
                    },
                });
            }
        }
        // Core text editors settle writes in the mount and have no controller registration.
        let text_value_port = (package == "fret-data"
            && matches!(
                self.tag,
                "text_input" | "text-input" | "text_area" | "text-area"
            ))
        .then_some(super::ControlPortSpec {
            default_prop: None,
            ..super::ControlPortSpec::value(PortKind::String)
        });
        let ports = self
            .ports()
            .iter()
            .chain(text_value_port.iter())
            .filter(|p| p.kind != PortKind::Action)
            .filter_map(|port| {
                let property = properties.iter_mut().find(|p| p.key == port.name)?;
                property.port = Some(port.name.into());
                if let Some(request) = port.request_action {
                    property.modes.insert(BindingMode::Write);
                    property.forward = true;
                    let payload = PayloadDescriptor::Value {
                        kind: property.kind.clone(),
                        nullable: property.nullable,
                        codec: property.codec.clone(),
                    };
                    if let Some(event) = events.iter_mut().find(|event| event.key == request) {
                        event.payload = payload;
                    } else {
                        events.push(EventDescriptor {
                            key: request.into(),
                            owner: "root".into(),
                            payload,
                        });
                    }
                }
                Some(PortDescriptor {
                    id: port.name.into(),
                    property: port.name.into(),
                    default: port.default_prop.map(str::to_owned),
                    request: port.request_action.map(str::to_owned),
                    phase: port.phase,
                    commit: if text_value_port.as_ref() == Some(port) {
                        vec![
                            CommitPolicy::Change,
                            CommitPolicy::Blur,
                            CommitPolicy::Enter,
                        ]
                    } else {
                        self.port_commit_policies(port.name).map_or_else(
                            || {
                                port.request_action
                                    .map_or_else(Vec::new, |_| vec![CommitPolicy::Change])
                            },
                            <[CommitPolicy]>::to_vec,
                        )
                    },
                })
            })
            .collect();
        let mut parts: Vec<_> = self
            .parts()
            .iter()
            .map(|part| PartDescriptor {
                id: part.name.into(),
                role: part.role,
                routes: part.routes.iter().map(|route| (*route).into()).collect(),
                placement: match part.placement {
                    PartPlacement::DirectChild => Placement::Child,
                    PartPlacement::Descendant => Placement::Descendant,
                    PartPlacement::DescendantOf(_) => Placement::DescendantOf,
                    PartPlacement::DirectChildOrChildOf(_) => Placement::ChildOrChildOf,
                },
                parent: match part.placement {
                    PartPlacement::DescendantOf(parent)
                    | PartPlacement::DirectChildOrChildOf(parent) => Some(parent.into()),
                    _ => None,
                },
                required_when: part.required_when.map(str::to_owned),
                min: part.min_count.try_into().expect("part minimum"),
                max: part.max_count.map(|n| n.try_into().expect("part maximum")),
                key: metadata
                    .keyed_parts
                    .iter()
                    .any(|id| id.0 == part.name)
                    .then(|| "item-key".into()),
                pair: part.paired_key.map(str::to_owned),
            })
            .collect();
        if let Some((role, routes)) = self.root_part {
            parts.push(PartDescriptor {
                id: "root".into(),
                role,
                placement: Placement::Root,
                min: 1,
                max: Some(1),
                parent: None,
                required_when: None,
                key: None,
                pair: None,
                routes: routes.iter().map(|route| (*route).into()).collect(),
            });
        }
        let mut outputs = BTreeMap::new();
        for name in metadata.visual_outputs {
            outputs.insert(*name, "root");
        }
        for projection in self.projections() {
            for name in projection.state_attrs {
                outputs
                    .entry(*name)
                    .or_insert(projection.part.map_or("root", |part| part.0));
            }
        }
        let mut outputs = outputs
            .into_iter()
            .map(|(key, source)| {
                (
                    key.to_owned(),
                    OutputDescriptor {
                        key: key.into(),
                        source: source.into(),
                        owner: OutputOwner::Controller,
                        kind: "Any".into(),
                        visibility: OutputVisibility::Public,
                        usage: OutputUse::Attribute,
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for port in self
            .ports()
            .iter()
            .filter(|port| port.kind != PortKind::Action)
        {
            if let Some(property) = properties.iter().find(|p| p.key == port.name) {
                let key = property.key.clone();
                outputs.insert(
                    key.clone(),
                    OutputDescriptor {
                        key,
                        source: "root".into(),
                        owner: OutputOwner::Controller,
                        kind: if property.nullable {
                            format!("{}?", property.kind)
                        } else {
                            property.kind.clone()
                        },
                        visibility: OutputVisibility::Public,
                        usage: OutputUse::Value,
                    },
                );
            }
        }
        let forward_groups = StyleGroup::ALL
            .into_iter()
            .map(|group| GroupDescriptor {
                id: group.id().into(),
                properties: properties
                    .iter()
                    .filter(|p| p.forward && group.allows(&p.key, &p.effects))
                    .map(|p| p.key.clone())
                    .collect(),
            })
            .collect();
        TagDescriptor {
            schema: DESCRIPTOR_SCHEMA,
            package: package.into(),
            key: self.tag.into(),
            contract,
            behavior: behavior.into(),
            capabilities: BTreeSet::new(),
            properties,
            positional: effective::builtin_positional(self.tag).map(str::to_owned),
            forward_groups,
            variants: Vec::new(),
            slots: Vec::new(),
            ports,
            parts,
            events,
            outputs: outputs.into_values().collect(),
            focus: FocusDescriptor {
                owner: metadata.focus_owner.map_or("root", |part| part.0).into(),
                parked_input: metadata.parked_input_keepalive,
            },
            active_descendant: metadata.active_descendant_target.map(|part| part.0.into()),
            public_parts: Vec::new(),
            adapters: self.adapters.map_or_else(Vec::new, |adapters| adapters()),
            reset_contract: self.reset_contract.map(|reset| ResetDescriptor {
                id: reset.id.into(),
                revoke: reset.revoke.iter().map(|value| (*value).into()).collect(),
                restore: reset.restore.iter().map(|value| (*value).into()).collect(),
            }),
            material_uniforms: Vec::new(),
            types: self.record_types(),
            assets: Vec::new(),
            directives: Vec::new(),
            property_coercions: self
                .property_coercions
                .iter()
                .map(|spec| PropertyCoercionDescriptor {
                    property: spec.property.into(),
                    runtime: spec.runtime.into(),
                    conversion: spec.conversion,
                })
                .collect(),
            port_domains: self
                .port_domains
                .iter()
                .map(|spec| PortDomainDescriptor {
                    port: spec.port.into(),
                    row_key: spec.row_key,
                    integer_prop: spec.integer_prop.map(str::to_owned),
                    nullable_prop: spec.nullable_prop.map(str::to_owned),
                })
                .collect(),
            template_ref_props: self
                .template_ref_props
                .iter()
                .map(|value| (*value).into())
                .collect(),
            virtual_source: match self.virtual_source_policy {
                VirtualSourcePolicy::Adapter => None,
                VirtualSourcePolicy::SlotThenRows { slot, rows } => Some(VirtualSourceDescriptor {
                    slot: slot.into(),
                    rows: rows.into(),
                }),
            },
            canonical_input: CanonicalInput::default(),
        }
    }
}
