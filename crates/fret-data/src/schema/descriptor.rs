//! Owned authoring contracts, independent of executable tag registration.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{PartPlacement, PortKind, PortPhase, PropType, TagSpec, WireValue};

pub const DESCRIPTOR_SCHEMA: u32 = 1;

macro_rules! record {
    ($(pub struct $name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? })*) => {
        $(#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name { $($(#[$attr])* pub $field: $ty),* })*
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
    Hit,
    Layout,
    Match,
    Paint,
    Privacy
});
closed_enum!(OutputOwner { Controller, Core });
closed_enum!(OutputVisibility { Public, Secret });
closed_enum!(OutputUse {
    Paint,
    PresenceBit,
    Attribute,
    Semantics,
    Input,
    Layout
});
closed_enum!(PublicCardinality { One, Optional });
closed_enum!(AdapterTopology { Fixed, Bounded });

record! {
    pub struct TagDescriptor {
        schema: u32, package: String, key: String, contract: u32, behavior: String,
        #[serde(deserialize_with = "unique_set")] capabilities: BTreeSet<String>, properties: Vec<PropertyDescriptor>, ports: Vec<PortDescriptor>,
        parts: Vec<PartDescriptor>, events: Vec<EventDescriptor>, outputs: Vec<OutputDescriptor>, focus: FocusDescriptor,
        active_descendant: Option<String>, public_parts: Vec<PublicPartDescriptor>, adapters: Vec<AdapterDescriptor>,
        types: Vec<TypeDescriptor>, assets: Vec<AssetDescriptor>, directives: Vec<DirectiveDescriptor>,
    }
    pub struct PropertyDescriptor {
        key: String, #[serde(rename = "type")] kind: String, nullable: bool,
        #[serde(deserialize_with = "unique_set")] modes: BTreeSet<BindingMode>, forward: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] port: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] #[serde(deserialize_with = "unique_set")] aliases: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] codec: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")] required: bool,
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_value")] default: Option<WireValue>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")] #[serde(deserialize_with = "unique_set")] effects: BTreeSet<PropertyEffect>,
    }
    pub struct PortDescriptor {
        id: String, property: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] default: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] request: Option<String>,
        phase: PortPhase, commit: Vec<CommitPolicy>,
    }
    pub struct PartDescriptor {
        id: String, placement: Placement, min: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")] parent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] required_when: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] max: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")] key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pair: Option<String>,
    }
    pub struct EventDescriptor { key: String, owner: String, payload: PayloadDescriptor }
    pub struct OutputDescriptor { key: String, source: String, owner: OutputOwner,
        #[serde(rename = "type")] kind: String, visibility: OutputVisibility, #[serde(rename = "use")] usage: OutputUse }
    pub struct FocusDescriptor { owner: String, parked_input: bool }
    pub struct PublicPartDescriptor { key: String, part: String, cardinality: PublicCardinality, #[serde(deserialize_with = "unique_set")] style_groups: BTreeSet<String> }
    pub struct AdapterDescriptor { id: String, viewport: String, topology: AdapterTopology, capacity: u32, reset: String, lease: String }
    pub struct TypeDescriptor { id: String, codec: String, fields: Vec<FieldDescriptor> }
    pub struct FieldDescriptor { key: String, #[serde(rename = "type")] kind: String, nullable: bool, required: bool, writable: bool }
    pub struct AssetDescriptor { id: String, codec: String, #[serde(deserialize_with = "unique_set")] capabilities: BTreeSet<String> }
    pub struct DirectiveDescriptor { key: String, payload: String, #[serde(deserialize_with = "unique_set")] owners: BTreeSet<String>, #[serde(deserialize_with = "unique_set")] capabilities: BTreeSet<String>, #[serde(deserialize_with = "unique_set")] dependencies: BTreeSet<String> }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum PayloadDescriptor {
    None {},
    Value {
        #[serde(rename = "type")]
        kind: String,
        nullable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
    },
}

fn unique_set<'de, D, T>(deserializer: D) -> Result<BTreeSet<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Ord,
{
    let mut result = BTreeSet::new();
    for value in Vec::<T>::deserialize(deserializer)? {
        if !result.insert(value) {
            return Err(serde::de::Error::custom("duplicate set member"));
        }
    }
    Ok(result)
}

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
    ) || descriptor.types.iter().any(|entry| entry.id == kind)
}

fn valid_codec(codec: &str) -> bool {
    matches!(
        codec,
        "registered-material-id" | "length-text" | "filter-text" | "logical-px"
    )
}

fn valid_capabilities(capabilities: &BTreeSet<String>) -> bool {
    capabilities
        .iter()
        .all(|capability| capability == "routed-input")
}

fn valid_default(
    property: &PropertyDescriptor,
    value: &WireValue,
    descriptor: &TagDescriptor,
) -> bool {
    use WireValue::{Array, Bool, Null, Number, Object, String};
    if !value.valid_tags() {
        return false;
    }
    if matches!(value, Null) {
        return property.nullable;
    }
    let tagged = matches!(value, Object(fields) if fields.contains_key("$u64"));
    let signed = matches!(value, Number(number) if number.get().fract() == 0.0 && (-9223372036854775808.0..9223372036854775808.0).contains(&number.get()));
    match property.kind.as_str() {
        "Any" | "Value" => true,
        "Bool" => matches!(value, Bool(_)),
        "String" | "Asset" | "NodeRef" | "Filter" | "Action" => matches!(value, String(_)),
        "Int" | "I64" => signed,
        "u64" | "U64" => tagged,
        "RowKey" => tagged || signed || matches!(value, String(_)),
        "Number" | "F64" => matches!(value, Number(_)),
        "Scalar" | "Length" | "Duration" | "Angle" | "Color" => {
            matches!(value, Number(_) | String(_))
        }
        "Material" | "Texture" => signed && matches!(value, Number(number) if number.get() >= 0.0),
        "Vec2" | "Vec3" | "Vec4" => {
            matches!(value, Array(values) if values.len() == usize::from(property.kind.as_bytes()[3] - b'0') && values.iter().all(|value| matches!(value, Number(_))))
        }
        "List" => matches!(value, Array(_)),
        "Object" => !tagged && matches!(value, Object(_)),
        kind => {
            !tagged
                && matches!(value, Object(_))
                && descriptor.types.iter().any(|entry| entry.id == kind)
        }
    }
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
    unique(d.types.iter().map(|p| p.id.as_str()), "type")?;
    unique(d.assets.iter().map(|p| p.id.as_str()), "asset")?;
    unique(d.directives.iter().map(|p| p.key.as_str()), "directive")?;
    let property = |key: &str| d.properties.iter().find(|p| p.key == key);
    let part = |id: &str| id == "root" || d.parts.iter().any(|p| p.id == id);
    for p in &d.properties {
        require(
            valid_kind(&p.kind, d)
                && !p.modes.is_empty()
                && p.codec.as_deref().is_none_or(valid_codec)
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
                    other.key != p.key && other.kind == p.kind && other.nullable == p.nullable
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
    for p in &d.parts {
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
    for event in &d.events {
        require(part(&event.owner), "dangling event owner")?;
        if let PayloadDescriptor::Value { kind, codec, .. } = &event.payload {
            require(
                valid_kind(kind, d) && codec.as_deref().is_none_or(valid_codec),
                "invalid event payload",
            )?;
        }
    }
    for output in &d.outputs {
        require(
            part(&output.source) && valid_kind(&output.kind, d),
            "invalid output source or type",
        )?;
    }
    for public in &d.public_parts {
        require(
            public.part == "root"
                || d.parts.iter().any(|part| {
                    part.id == public.part
                        && part.max == Some(1)
                        && (public.cardinality == PublicCardinality::Optional || part.min == 1)
                }),
            "invalid public part cardinality",
        )?;
    }
    for adapter in &d.adapters {
        require(
            part(&adapter.viewport)
                && adapter.capacity > 0
                && !adapter.reset.is_empty()
                && !adapter.lease.is_empty(),
            "invalid adapter",
        )?;
    }
    for ty in &d.types {
        require(
            valid_codec(&ty.codec) && ty.fields.iter().all(|field| valid_kind(&field.kind, d)),
            "invalid record codec or field type",
        )?;
        unique(
            ty.fields.iter().map(|field| field.key.as_str()),
            "record field",
        )?;
    }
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

impl TagDescriptor {
    pub fn from_json(source: &str) -> Result<Self, DescriptorError> {
        let descriptor = super::canonical_json::from_str(source)
            .map_err(|error| DescriptorError(error.to_string()))?;
        validate_descriptor(&descriptor)?;
        Ok(descriptor)
    }
    /// Canonical UTF-8 JSON with object keys sorted by UTF-16 code units.
    pub fn canonical_json(&self) -> String {
        super::canonical_json::to_string(self)
    }

    pub fn digest(&self) -> String {
        super::sha256::digest(self.canonical_json().as_bytes())
    }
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
        super::canonical_json::from_str(source).map_err(|error| DescriptorError(error.to_string()))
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
            actual.parts == projected.parts,
            "runtime part contract mismatch",
        )?;
        require(
            actual.ports.len() == projected.ports.len()
                && actual
                    .ports
                    .iter()
                    .zip(&projected.ports)
                    .all(|(actual, projected)| {
                        actual.property == projected.property
                            && actual.default == projected.default
                            && actual.request == projected.request
                            && actual.phase == projected.phase
                            && actual.commit == projected.commit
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
            let compatible = property(&actual).zip(property(&projected)).is_some_and(
                |(actual_id, projected_id)| {
                    let actual = &actual.properties[actual_id];
                    let projected = &projected.properties[projected_id];
                    actual.kind == projected.kind
                        && actual.nullable == projected.nullable
                        && actual.modes == projected.modes
                },
            );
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
    match kind {
        PropType::Value(crate::ValueKind::Str) => "String".into(),
        PropType::Value(kind) => format!("{kind:?}"),
        PropType::Text => "String".into(),
        PropType::Enum(_) => "String".into(),
        kind => format!("{kind:?}"),
    }
}

impl TagSpec {
    /// Projects the static authoring portion of a host registration into owned data.
    pub fn descriptor(&self, package: &str, contract: u32, behavior: &str) -> TagDescriptor {
        let mut properties: Vec<_> = self
            .properties()
            .map(|p| PropertyDescriptor {
                key: p.name.into(),
                kind: property_kind(p.kind),
                nullable: matches!(p.kind, PropType::Any),
                modes: [BindingMode::Fixed, BindingMode::Read].into(),
                forward: false,
                port: None,
                aliases: super::property_aliases(self.tag, p.name)
                    .map(str::to_owned)
                    .collect(),
                codec: None,
                required: p.required,
                default: None,
                effects: BTreeSet::new(),
            })
            .collect();
        let metadata = self.control_metadata();
        if !metadata.keyed_parts.is_empty() && !properties.iter().any(|p| p.key == "item-key") {
            properties.push(PropertyDescriptor {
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
                effects: BTreeSet::new(),
            });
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
                        kind: kind.into(),
                        nullable: false,
                        codec: None,
                    },
                ),
            })
            .collect();
        let ports = self
            .ports()
            .iter()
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
                    commit: self.port_commit_policies(port.name).map_or_else(
                        || {
                            port.request_action
                                .map_or_else(Vec::new, |_| vec![CommitPolicy::Change])
                        },
                        <[CommitPolicy]>::to_vec,
                    ),
                })
            })
            .collect();
        let parts = self
            .parts()
            .iter()
            .map(|part| PartDescriptor {
                id: part.name.into(),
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
        TagDescriptor {
            schema: DESCRIPTOR_SCHEMA,
            package: package.into(),
            key: self.tag.into(),
            contract,
            behavior: behavior.into(),
            capabilities: BTreeSet::new(),
            properties,
            ports,
            parts,
            events,
            outputs: outputs
                .into_iter()
                .map(|(key, source)| OutputDescriptor {
                    key: key.into(),
                    source: source.into(),
                    owner: OutputOwner::Controller,
                    kind: "Any".into(),
                    visibility: OutputVisibility::Public,
                    usage: OutputUse::Attribute,
                })
                .collect(),
            focus: FocusDescriptor {
                owner: metadata.focus_owner.map_or("root", |part| part.0).into(),
                parked_input: metadata.parked_input_keepalive,
            },
            active_descendant: metadata.active_descendant_target.map(|part| part.0.into()),
            public_parts: Vec::new(),
            adapters: Vec::new(),
            types: Vec::new(),
            assets: Vec::new(),
            directives: Vec::new(),
        }
    }
}
