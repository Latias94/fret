use std::{collections::BTreeMap, fmt::Write, sync::Arc};

use fret_core::layout::{Length, SafeEdge};
use rustc_hash::FxHashMap;

use crate::{
    ActionId, ActionInterner, UiValue, ValueKind,
    blueprint::{Parsed, invalid},
    lowering::types::{LinkedType, Members, Type, TypeGraph, TypeId},
    patch::CompiledModule,
    schema::{
        MAX_NAMED_PAYLOAD_FIELDS,
        canonical_json::{JsonValue, canonical_u64, parse_json, quote},
        is_named_payload_field,
    },
    value::UiObject,
};

pub(crate) const MAX_WIRE_DEPTH: usize = 126;
const MAX_JS_SAFE_INT: i64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireCodec {
    MaterialId,
    LengthText,
    LogicalPx,
    FilterText,
}

impl WireCodec {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "registered-material-id" => Self::MaterialId,
            "length-text" => Self::LengthText,
            "logical-px" => Self::LogicalPx,
            "filter-text" => Self::FilterText,
            _ => return None,
        })
    }

    pub(crate) fn kind(self) -> ValueKind {
        match self {
            Self::MaterialId => ValueKind::I64,
            Self::LengthText | Self::LogicalPx => ValueKind::Length,
            Self::FilterText => ValueKind::Str,
        }
    }

    pub(crate) fn decode(self, value: &UiValue) -> Option<UiValue> {
        let decoded = match self {
            Self::MaterialId => {
                let id = match value {
                    UiValue::U64(id) => u32::try_from(*id).ok()?,
                    UiValue::I64(id) => u32::try_from(*id).ok()?,
                    _ => return None,
                };
                UiValue::I64(i64::from(id))
            }
            Self::LengthText => match value {
                UiValue::Str(text) if crate::expr::valid_calc_length(text) => value.clone(),
                UiValue::Str(text) => {
                    if let Some(length) = value.length() {
                        UiValue::Length(length)
                    } else {
                        let length = crate::blueprint::literal_string(text)??;
                        if !matches!(length, UiValue::Length(_)) {
                            return None;
                        }
                        length
                    }
                }
                UiValue::Length(_) => value.clone(),
                _ => return None,
            },
            Self::LogicalPx => {
                let length = value.length()?;
                if !matches!(length, Length::Px(_)) {
                    return None;
                }
                UiValue::Length(length)
            }
            Self::FilterText => {
                if value.as_str().is_none() || !crate::patch::valid_filter(value) {
                    return None;
                }
                value.clone()
            }
        };
        crate::value::value_is_finite(&decoded).then_some(decoded)
    }

    fn decode_action(self, value: &UiValue) -> Option<UiValue> {
        match value {
            UiValue::Null => Some(UiValue::Null),
            UiValue::Length(Length::Calc(_)) => None,
            _ => self.decode(value),
        }
    }

    fn encode_action(self, value: UiValue) -> Option<UiValue> {
        match (self, value) {
            (_, UiValue::Null) => Some(UiValue::Null),
            (Self::LengthText, UiValue::Length(length)) => length_text(length).map(UiValue::from),
            (Self::LengthText, value @ UiValue::Str(_))
                if value.as_str().is_some_and(crate::expr::valid_calc_length) =>
            {
                Some(value)
            }
            (Self::LogicalPx, UiValue::Length(Length::Px(px))) if px.is_finite() => {
                Some(UiValue::F64(f64::from(px)))
            }
            (Self::MaterialId, value @ UiValue::I64(_)) => self.decode(&value),
            (Self::MaterialId, UiValue::F64(number)) => {
                let id = number as u32;
                (number == f64::from(id)).then_some(UiValue::I64(i64::from(id)))
            }
            (Self::FilterText, value) => self.decode(&value),
            _ => None,
        }
    }
}

fn length_text(length: Length) -> Option<String> {
    let length = UiValue::Length(length).length()?;
    let (number, unit) = match length {
        Length::Px(number) => (number, "px"),
        Length::Percent(number) => (number, "%"),
        Length::Vw(number) => (number, "vw"),
        Length::Vh(number) => (number, "vh"),
        Length::Vmin(number) => (number, "vmin"),
        Length::Vmax(number) => (number, "vmax"),
        Length::Rem(number) => (number, "rem"),
        Length::Auto => return Some("auto".into()),
        Length::MinContent => return Some("min-content".into()),
        Length::MaxContent => return Some("max-content".into()),
        Length::SafeInset(edge, offset) => {
            let side = match edge {
                SafeEdge::Top => "top",
                SafeEdge::Right => "right",
                SafeEdge::Bottom => "bottom",
                SafeEdge::Left => "left",
                SafeEdge::InlineStart => "start",
                SafeEdge::InlineEnd => "end",
            };
            return Some(format!("safe-{side}{:+}", canonical_zero(offset)));
        }
        Length::Calc(_) => return None,
    };
    Some(format!("{}{unit}", canonical_zero(number)))
}

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 { 0.0 } else { value }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionWirePayload {
    NoPayload,
    Payload(UiValue),
    /// Named arguments, represented as a plain object in a runtime action.
    Fields(Arc<UiObject>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ActionSignature {
    payload: Option<LinkedType>,
    codec: Option<WireCodec>,
}

pub(crate) fn valid_dynamic_payload(value: &UiValue, depth: usize) -> bool {
    depth < MAX_WIRE_DEPTH
        && match value {
            UiValue::List(values) => values
                .iter()
                .all(|value| valid_dynamic_payload(value, depth + 1)),
            UiValue::Object(fields) => fields
                .iter()
                .all(|(key, value)| key != "$u64" && valid_dynamic_payload(value, depth + 1)),
            UiValue::Null | UiValue::Bool(_) | UiValue::I64(_) | UiValue::Str(_) => true,
            UiValue::U64(_) => depth + 1 < MAX_WIRE_DEPTH,
            UiValue::F64(value) => value.is_finite(),
            _ => false,
        }
}

impl ActionSignature {
    pub(crate) fn from_node(
        node: &crate::BlueprintNode,
        payload: Option<LinkedType>,
    ) -> Parsed<Self> {
        if payload.as_ref().is_some_and(LinkedType::contains_node_ref) {
            return Err(invalid(
                node.span,
                "NodeRef has no generic action wire codec",
            ));
        }
        let codec = node
            .text("@codec")
            .map(|name| WireCodec::named(name).ok_or_else(|| invalid(node.span, "unknown codec")))
            .transpose()?;
        if let Some(codec) = codec {
            let positional = payload
                .as_ref()
                .filter(|ty| !matches!(ty.graph.get_type(ty.id), Some(Type::PayloadFields(_))));
            let Some(ty) = positional else {
                return Err(invalid(
                    node.span,
                    "Codec requires a single positional payload",
                ));
            };
            if !ty.accepts_kind(codec.kind()) {
                return Err(invalid(
                    node.span,
                    "Codec is incompatible with the declared type",
                ));
            }
        } else if let Some(ty) = &payload
            && matches!(ty.graph.get_type(ty.id), Some(Type::PayloadFields(_)))
            && !named_payload_is_wire_representable(ty)
        {
            return Err(invalid(
                node.span,
                "named action payload field has no wire representation",
            ));
        }
        Ok(Self { payload, codec })
    }

    pub(crate) fn accepts(&self, value: Option<&UiValue>) -> bool {
        ActionWireSchema {
            payload: self
                .payload
                .as_ref()
                .map(|ty| ValueSchema::new(&ty.graph, ty.id)),
            codec: self.codec,
        }
        .accepts(value)
    }

    pub(crate) fn accepts_arity(&self, supplied: bool) -> bool {
        self.payload.is_some() == supplied
    }

    pub(crate) fn accepts_call(&self, kind: PayloadKind, dynamic: bool) -> bool {
        let declared = match &self.payload {
            None => PayloadKind::Absent,
            Some(ty) if matches!(ty.graph.get_type(ty.id), Some(Type::PayloadFields(_))) => {
                PayloadKind::Fields
            }
            Some(_) => PayloadKind::Value,
        };
        declared == kind && (!dynamic || declared != PayloadKind::Fields)
    }

    pub(crate) fn accepts_kind(&self, actual: ValueKind) -> bool {
        let Some(payload) = &self.payload else {
            return false;
        };
        if actual == ValueKind::Null {
            return payload.accepts_kind(actual);
        }
        match self.codec {
            Some(WireCodec::MaterialId) => matches!(actual, ValueKind::I64 | ValueKind::U64),
            Some(WireCodec::LengthText) => matches!(actual, ValueKind::Str | ValueKind::Length),
            Some(WireCodec::LogicalPx) => matches!(
                actual,
                ValueKind::I64 | ValueKind::U64 | ValueKind::F64 | ValueKind::Length
            ),
            Some(WireCodec::FilterText) => actual == ValueKind::Str,
            None => payload.accepts_kind(actual),
        }
    }
}

fn named_payload_is_wire_representable(ty: &LinkedType) -> bool {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut pending = vec![ty.id];
    while let Some(id) = pending.pop() {
        let id = ty.graph.nonnull(id);
        if !seen.insert(id) {
            continue;
        }
        match ty.graph.get_type(id) {
            Some(Type::PayloadFields(fields) | Type::Record(fields)) => {
                pending.extend(fields.iter().map(|(_, ty)| *ty));
            }
            Some(Type::List(item) | Type::Map(item) | Type::Consensus(item)) => pending.push(*item),
            Some(Type::Nominal(_)) => match ty.graph.nominal_type(id).map(|(_, members)| members) {
                Some(Members::Struct(fields)) => {
                    pending.extend(fields.iter().map(|(_, ty, _)| *ty))
                }
                Some(Members::Enum(cases)) => {
                    pending.extend(cases.iter().filter_map(|(_, ty)| *ty))
                }
                Some(Members::Tagged(_, cases)) => pending.extend(cases.iter().map(|(_, ty)| *ty)),
                None => return false,
            },
            Some(
                Type::Scalar(
                    _,
                    ValueKind::Color
                    | ValueKind::Vec2
                    | ValueKind::Vec3
                    | ValueKind::Vec4
                    | ValueKind::Texture,
                )
                | Type::NodeRef,
            )
            | None => return false,
            Some(Type::Scalar(name, _)) if name == "RichText" => return false,
            _ => {}
        }
    }
    true
}

#[derive(Clone, Copy)]
struct ActionWireSchema<'a> {
    payload: Option<ValueSchema<'a>>,
    codec: Option<WireCodec>,
}

impl<'a> ActionWireSchema<'a> {
    fn for_action(module: &'a CompiledModule, action: &str) -> Result<Self, ActionWireError> {
        #[cfg(feature = "source")]
        if module.omega_bundle().is_some() {
            let descriptor = module
                .action_descriptor(action)
                .ok_or(ActionWireError::UnknownAction)?;
            if descriptor.payload_layout_hash != 0 {
                return Err(ActionWireError::InvalidValue);
            }
            return Ok(Self {
                payload: None,
                codec: None,
            });
        }
        let declaration = module
            .documents()
            .declarations("action")
            .find(|node| node.name().ok() == Some(action))
            .ok_or(ActionWireError::UnknownAction)?;
        let graph = module.type_graph();
        Ok(Self {
            payload: graph
                .declaration_type(declaration.span)
                .map(|id| ValueSchema::new(graph, id)),
            codec: declaration.text("@codec").and_then(WireCodec::named),
        })
    }

    fn payload_kind(self) -> PayloadKind {
        match self.payload {
            None => PayloadKind::Absent,
            Some(schema) if schema.is_named_fields() => PayloadKind::Fields,
            Some(_) => PayloadKind::Value,
        }
    }

    fn wire_type(self) -> Option<ValueSchema<'a>> {
        if self.codec.is_some() {
            // A codec validates its own representation before the logical type is checked.
            None
        } else {
            self.payload
        }
    }

    fn accepts(self, value: Option<&UiValue>) -> bool {
        match (self.payload, value) {
            (None, None) => true,
            (Some(ty), Some(value)) => match self.codec {
                Some(codec) => codec
                    .decode_action(value)
                    .is_some_and(|decoded| ty.accepts(&decoded)),
                None => ty.accepts(value),
            },
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct ValueSchema<'a> {
    graph: &'a TypeGraph,
    id: TypeId,
    // A named enum case wraps the linked fields in one extra object.
    fields_wrapper: bool,
}

impl<'a> ValueSchema<'a> {
    fn new(graph: &'a TypeGraph, id: TypeId) -> Self {
        Self {
            graph,
            id,
            fields_wrapper: false,
        }
    }

    fn ty(self) -> Option<&'a Type> {
        self.graph.get_type(self.graph.nonnull(self.id))
    }

    fn accepts(self, value: &UiValue) -> bool {
        self.graph.accepts(self.id, value, 0)
    }

    fn is_named_fields(self) -> bool {
        matches!(self.ty(), Some(Type::PayloadFields(_)))
    }

    // RowKey includes an unsigned branch. Bare Object and List have dynamic contents.
    fn recognizes_unsigned_tag(self) -> bool {
        matches!(
            self.ty(),
            Some(
                Type::Value
                    | Type::RowKey
                    | Type::Scalar(_, ValueKind::U64 | ValueKind::Object | ValueKind::List)
            )
        )
    }

    fn item(self) -> Option<Self> {
        let Type::List(id) = self.ty()? else {
            return None;
        };
        Some(Self { id: *id, ..self })
    }

    fn object<'value>(self, text: impl FnOnce(&str) -> Option<&'value str>) -> Self {
        if let Some((_, Members::Tagged(tag, cases))) =
            self.graph.nominal_type(self.graph.nonnull(self.id))
            && let Some(case) = text(tag)
            && let Some((_, id)) = cases.iter().find(|(name, _)| name == case)
        {
            return Self { id: *id, ..self };
        }
        self
    }

    fn field(self, key: &str) -> Option<Self> {
        if self.fields_wrapper {
            return (key == "fields").then(|| Self::new(self.graph, self.id));
        }
        let base = self.graph.nonnull(self.id);
        let id = match self.graph.get_type(base)? {
            Type::Map(item) => *item,
            Type::PayloadFields(fields) | Type::Record(fields) => fields
                .iter()
                .find_map(|(name, id)| (name == key).then_some(*id))?,
            Type::Nominal(_) => match self.graph.nominal_type(base)?.1 {
                Members::Struct(fields) => fields
                    .iter()
                    .find_map(|(name, id, _)| (name == key).then_some(*id))?,
                Members::Enum(_) => {
                    let id = self.graph.case(base, key).flatten()?;
                    let mut schema = Self::new(self.graph, id);
                    schema.fields_wrapper = schema.is_named_fields();
                    return Some(schema);
                }
                Members::Tagged(..) => return None,
            },
            Type::Consensus(_) => self.graph.case(base, key).flatten()?,
            _ => return None,
        };
        Some(Self { id, ..self })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionWireEnvelope {
    pub action: String,
    pub payload: ActionWirePayload,
}

#[derive(Debug, thiserror::Error)]
pub enum ActionWireError {
    #[error("unknown host action ID")]
    UnknownAction,
    #[error("invalid action wire envelope")]
    InvalidEnvelope,
    #[error("unsupported or invalid action wire value")]
    InvalidValue,
    #[error("action wire integer is outside JavaScript's safe signed integer range")]
    UnsafeJsInteger,
    #[error("{0}")]
    Json(String),
}

impl CompiledModule {
    /// Looks up the compiler's ABI descriptor for a named Route Ω host action.
    #[cfg(feature = "source")]
    pub fn action_descriptor(&self, name: &str) -> Option<fret_loader::ActionDesc> {
        let bus = self.omega_bundle()?.host_bus()?;
        let hash = fret_loader::blake3_64(name.as_bytes());
        (0..bus.header.action_count as usize)
            .find_map(|index| bus.action(index).filter(|action| action.key_hash == hash))
    }

    /// Fingerprints the linked `extern` and `action` wire contracts for host bindings.
    /// Includes nested types, write authority, privacy and codecs. Source spans,
    /// declaration order, and presentation do not participate.
    pub fn host_schema_hash(&self) -> u64 {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.omega_bundle() {
            let hash = bundle.header().binding_hash;
            return u64::from_le_bytes(hash[..8].try_into().expect("eight hash bytes"));
        }
        let declarations = ["extern", "action"]
            .into_iter()
            .flat_map(|tag| self.documents().declarations(tag))
            .filter_map(|node| Some(((node.tag.as_str(), node.name().ok()?), node)))
            .collect::<BTreeMap<_, _>>();
        let mut schema = SchemaHash::tagged("fret-host-schema-v1");
        let mut types = TypeHashes {
            graph: self.type_graph(),
            hashes: FxHashMap::default(),
        };
        for ((tag, name), node) in declarations {
            schema.text(tag);
            schema.text(name);
            schema.text(node.text("@codec").unwrap_or_default());
            if tag == "extern" {
                schema.flag(node.flag("read-only"));
                schema.flag(node.prop("@secret").is_some());
            }
            let id = types.graph.declaration_type(node.span);
            types.add_type(&mut schema, id);
            if tag == "extern" && id.is_none() {
                schema.text(node.arg(1).and_then(|arg| arg.as_str()).unwrap_or_default());
                schema.flag(node.prop("@nullable").is_some());
            }
        }
        schema.0
    }
}

// Stable FNV-1a over framed strings and fixed-width little-endian values.
struct SchemaHash(u64);

impl SchemaHash {
    fn tagged(tag: &str) -> Self {
        let mut hash = Self(0xcbf2_9ce4_8422_2325);
        hash.text(tag);
        hash
    }

    fn add(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn text(&mut self, value: &str) {
        self.add(&(value.len() as u64).to_le_bytes());
        self.add(value.as_bytes());
    }

    fn flag(&mut self, value: bool) {
        self.add(&[u8::from(value)]);
    }
}

struct TypeHashes<'a> {
    graph: &'a TypeGraph,
    hashes: FxHashMap<TypeId, u64>,
}

impl TypeHashes<'_> {
    fn add_type(&mut self, hash: &mut SchemaHash, id: Option<TypeId>) {
        hash.flag(id.is_some());
        if let Some(id) = id {
            hash.add(&self.hash(id).to_le_bytes());
        }
    }

    fn hash(&mut self, id: TypeId) -> u64 {
        if let Some(hash) = self.hashes.get(&id) {
            return *hash;
        }
        let ty = self.graph.get_type(id).expect("linked type");
        let hash = match ty {
            Type::Value => SchemaHash::tagged("value"),
            Type::RowKey => SchemaHash::tagged("row-key"),
            Type::NodeRef => SchemaHash::tagged("node-ref"),
            Type::Auto => SchemaHash::tagged("auto"),
            Type::Size => SchemaHash::tagged("size"),
            Type::TrackSize => SchemaHash::tagged("track-size"),
            Type::Scalar(name, _) => {
                let mut hash = SchemaHash::tagged("scalar");
                hash.text(name);
                hash
            }
            Type::List(inner)
            | Type::Map(inner)
            | Type::Nullable(inner)
            | Type::Consensus(inner) => {
                let tag = match ty {
                    Type::List(_) => "list",
                    Type::Map(_) => "map",
                    Type::Nullable(_) => "nullable",
                    _ => "consensus",
                };
                let mut hash = SchemaHash::tagged(tag);
                self.add_type(&mut hash, Some(*inner));
                hash
            }
            Type::Action(inner) => {
                let mut hash = SchemaHash::tagged("action");
                self.add_type(&mut hash, *inner);
                hash
            }
            Type::Union(labels) => {
                let mut hash = SchemaHash::tagged("union");
                for label in labels {
                    hash.text(label);
                }
                hash
            }
            Type::Record(fields) | Type::PayloadFields(fields) => {
                let tag = if matches!(ty, Type::Record(_)) {
                    "record"
                } else {
                    "fields"
                };
                let mut hash = SchemaHash::tagged(tag);
                for (name, id) in fields {
                    hash.text(name);
                    self.add_type(&mut hash, Some(*id));
                }
                hash
            }
            Type::Nominal(_) => self.nominal(id),
        };
        self.hashes.insert(id, hash.0);
        hash.0
    }

    fn nominal(&mut self, id: TypeId) -> SchemaHash {
        let (name, members) = self.graph.nominal_type(id).expect("linked nominal type");
        let mut hash = SchemaHash::tagged("nominal");
        // Executable records can qualify a type or expand its generic arguments.
        // The wire uses its authored symbol and linked members in either form.
        let symbol = name.split_once('<').map_or(name, |(head, _)| head);
        hash.text(symbol.rsplit("::").next().unwrap_or(symbol));
        match members {
            Members::Struct(fields) => {
                hash.text("struct");
                for (name, id, required) in fields {
                    hash.text(name);
                    self.add_type(&mut hash, Some(*id));
                    hash.flag(*required);
                }
            }
            Members::Enum(cases) => {
                hash.text("enum");
                for (name, id) in cases {
                    hash.text(name);
                    self.add_type(&mut hash, *id);
                }
            }
            Members::Tagged(tag, cases) => {
                hash.text("tagged");
                hash.text(tag);
                for (name, id) in cases {
                    hash.text(name);
                    self.add_type(&mut hash, Some(*id));
                }
            }
        }
        hash
    }
}

impl ActionWireEnvelope {
    /// Normalizes a wire or runtime payload using the action's linked codec name.
    /// An explicit null is preserved for the caller's linked type to validate.
    pub fn decode_payload_with_codec(codec: &str, value: &UiValue) -> Option<UiValue> {
        WireCodec::named(codec)?.decode_action(value)
    }

    /// Encodes a linked logical payload into the codec's canonical wire value.
    /// The caller validates the logical type and whether it permits null.
    pub fn encode_payload_with_codec(codec: &str, value: UiValue) -> Option<UiValue> {
        WireCodec::named(codec)?.encode_action(value)
    }

    /// Wraps a runtime action with an absent or positional payload.
    pub fn from_action(
        interner: &ActionInterner,
        action: ActionId,
        payload: Option<UiValue>,
    ) -> Result<Self, ActionWireError> {
        let action = interner
            .resolve(action)
            .filter(|name| !name.is_empty())
            .ok_or(ActionWireError::UnknownAction)?;
        Ok(Self {
            action: action.into(),
            payload: payload.map_or(ActionWirePayload::NoPayload, ActionWirePayload::Payload),
        })
    }

    /// Wraps a runtime action using its declared payload shape and wire codec.
    pub fn from_action_with_schema(
        interner: &ActionInterner,
        action: ActionId,
        payload: Option<UiValue>,
        module: &CompiledModule,
    ) -> Result<Self, ActionWireError> {
        let mut envelope = Self::from_action(interner, action, payload)?;
        let schema = ActionWireSchema::for_action(module, &envelope.action)?;
        envelope.payload = match (schema.payload_kind(), envelope.payload) {
            (PayloadKind::Absent, ActionWirePayload::NoPayload) => ActionWirePayload::NoPayload,
            (PayloadKind::Fields, ActionWirePayload::Payload(value @ UiValue::Object(_)))
                if schema.accepts(Some(&value)) =>
            {
                let UiValue::Object(fields) = value else {
                    unreachable!()
                };
                ActionWirePayload::Fields(fields)
            }
            (PayloadKind::Value, ActionWirePayload::Payload(mut value)) => {
                if let Some(codec) = schema.codec
                    && (matches!(value, UiValue::Length(_)) || !schema.accepts(Some(&value)))
                {
                    value = codec
                        .encode_action(value)
                        .ok_or(ActionWireError::InvalidValue)?;
                }
                if !schema.accepts(Some(&value)) {
                    return Err(ActionWireError::InvalidValue);
                }
                ActionWirePayload::Payload(value)
            }
            _ => return Err(ActionWireError::InvalidValue),
        };
        Ok(envelope)
    }

    /// Decodes an envelope whose positional payload or named field values use `Value`.
    pub fn from_json(source: &str) -> Result<Self, ActionWireError> {
        Self::decode_json(source, None, false)
    }

    /// Decodes and validates an envelope using the module's declared host action signature.
    /// Codec-backed payloads retain their wire representation in the envelope.
    /// Named payloads contain the decoded field object.
    pub fn from_json_with_schema(
        source: &str,
        module: &CompiledModule,
    ) -> Result<Self, ActionWireError> {
        Self::decode_json(source, Some(module), false)
    }

    /// Decodes original JSON text for a JavaScript `Number` host. All bare integer
    /// lexemes must be in `[-(2^53 - 1), 2^53 - 1]`, including inside dynamic values.
    /// Decimal and exponent spellings represent floating-point numbers. Tagged `u64` is exact.
    pub fn from_js_safe_json(source: &str) -> Result<Self, ActionWireError> {
        Self::decode_json(source, None, true)
    }

    /// Applies the JavaScript integer guard and the module's linked action schema.
    /// Pass the original JSON text before any JavaScript parsing or reserialization.
    pub fn from_js_safe_json_with_schema(
        source: &str,
        module: &CompiledModule,
    ) -> Result<Self, ActionWireError> {
        Self::decode_json(source, Some(module), true)
    }

    fn decode_json(
        source: &str,
        module: Option<&CompiledModule>,
        js_safe: bool,
    ) -> Result<Self, ActionWireError> {
        let JsonValue::Object(mut fields) =
            parse_json(source).map_err(|error| ActionWireError::Json(error.to_string()))?
        else {
            return Err(ActionWireError::InvalidEnvelope);
        };
        let Some(JsonValue::String(action)) = fields.remove("action") else {
            return Err(ActionWireError::InvalidEnvelope);
        };
        let payload = fields.remove("payload");
        if action.is_empty() || !fields.is_empty() {
            return Err(ActionWireError::InvalidEnvelope);
        }
        let (kind, value) = PayloadKind::from_json(payload)?;
        let schema = module
            .map(|module| ActionWireSchema::for_action(module, &action))
            .transpose()?;
        if schema.is_some_and(|schema| schema.payload_kind() != kind) {
            return Err(ActionWireError::InvalidValue);
        }
        if js_safe {
            validate_js_integers(source)?;
        }
        let value = value
            .map(|value| decode_value(value, schema.and_then(ActionWireSchema::wire_type)))
            .transpose()?;
        if schema.is_some_and(|schema| !schema.accepts(value.as_ref())) {
            return Err(ActionWireError::InvalidValue);
        }
        let payload = match (kind, value) {
            (PayloadKind::Absent, None) => ActionWirePayload::NoPayload,
            (PayloadKind::Value, Some(value)) => ActionWirePayload::Payload(value),
            (PayloadKind::Fields, Some(UiValue::Object(fields))) if valid_field_object(&fields) => {
                ActionWirePayload::Fields(fields)
            }
            _ => return Err(ActionWireError::InvalidValue),
        };
        Ok(Self { action, payload })
    }

    /// Encodes an envelope whose positional payload or named field values use `Value`.
    pub fn to_json(&self) -> Result<String, ActionWireError> {
        self.encode_json(None, false)
    }

    /// Validates and encodes an envelope using the module's declared host action signature.
    /// Supply the wire representation for payloads with a registered codec.
    /// Named arguments require the [`ActionWirePayload::Fields`] variant.
    pub fn to_json_with_schema(&self, module: &CompiledModule) -> Result<String, ActionWireError> {
        self.encode_json(Some(module), false)
    }

    /// Encodes dynamic payloads for `JSON.parse`, rejecting signed integers outside its safe range.
    /// Unsigned integers retain their exact decimal string wrapper.
    pub fn to_js_safe_json(&self) -> Result<String, ActionWireError> {
        self.encode_json(None, true)
    }

    /// Applies both schema validation and the signed integer guard before sending JSON to JavaScript.
    pub fn to_js_safe_json_with_schema(
        &self,
        module: &CompiledModule,
    ) -> Result<String, ActionWireError> {
        self.encode_json(Some(module), true)
    }

    fn encode_json(
        &self,
        module: Option<&CompiledModule>,
        js_safe: bool,
    ) -> Result<String, ActionWireError> {
        if self.action.is_empty() {
            return Err(ActionWireError::InvalidEnvelope);
        }
        let schema = module
            .map(|module| ActionWireSchema::for_action(module, &self.action))
            .transpose()?;
        let fields_value;
        let (kind, value) = match &self.payload {
            ActionWirePayload::NoPayload => (PayloadKind::Absent, None),
            ActionWirePayload::Payload(value) => (PayloadKind::Value, Some(value)),
            ActionWirePayload::Fields(fields) => {
                fields_value = UiValue::Object(Arc::clone(fields));
                (PayloadKind::Fields, Some(&fields_value))
            }
        };
        if schema.is_some_and(|schema| schema.payload_kind() != kind || !schema.accepts(value)) {
            return Err(ActionWireError::InvalidValue);
        }
        let mut output = String::from("{\"action\":");
        quote(&self.action, &mut output);
        output.push_str(",\"payload\":");
        match value {
            None => output.push_str("\"absent\""),
            Some(value) => {
                let named = kind == PayloadKind::Fields;
                if named && !value.as_object().is_some_and(valid_field_object) {
                    return Err(ActionWireError::InvalidValue);
                }
                output.push_str(if named { "{\"fields\":" } else { "{\"value\":" });
                encode_value(
                    value,
                    schema.and_then(ActionWireSchema::wire_type),
                    &mut output,
                    0,
                    js_safe,
                )?;
                output.push('}');
            }
        }
        output.push('}');
        Ok(output)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PayloadKind {
    Absent,
    Value,
    Fields,
}

impl PayloadKind {
    fn from_json(value: Option<JsonValue>) -> Result<(Self, Option<JsonValue>), ActionWireError> {
        match value {
            Some(JsonValue::String(value)) if value == "absent" => Ok((Self::Absent, None)),
            Some(JsonValue::Object(mut fields)) if fields.len() == 1 => {
                if let Some(value) = fields.remove("value") {
                    Ok((Self::Value, Some(value)))
                } else if let Some(value) = fields.remove("fields") {
                    Ok((Self::Fields, Some(value)))
                } else {
                    Err(ActionWireError::InvalidEnvelope)
                }
            }
            _ => Err(ActionWireError::InvalidEnvelope),
        }
    }
}

fn valid_field_object(fields: &UiObject) -> bool {
    (1..=MAX_NAMED_PAYLOAD_FIELDS).contains(&fields.len())
        && fields.keys().all(|key| is_named_payload_field(key))
}

fn is_js_safe_int(value: i64) -> bool {
    (-MAX_JS_SAFE_INT..=MAX_JS_SAFE_INT).contains(&value)
}

// The shared JSON parser has already validated the syntax. Check the original
// lexeme here because a bare integer larger than i64 is represented as a float
// in dynamic JSON values, just like an explicitly floating-point lexeme.
fn validate_js_integers(source: &str) -> Result<(), ActionWireError> {
    let mut bytes = source.bytes().enumerate().peekable();
    while let Some((start, byte)) = bytes.next() {
        match byte {
            b'"' => {
                while let Some((_, byte)) = bytes.next() {
                    match byte {
                        b'\\' => {
                            bytes.next();
                        }
                        b'"' => break,
                        _ => {}
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                while bytes
                    .next_if(|&(_, byte)| {
                        matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                    })
                    .is_some()
                {}
                let end = bytes.peek().map_or(source.len(), |(offset, _)| *offset);
                let number = &source[start..end];
                if !number.contains(['.', 'e', 'E']) && !number.parse().is_ok_and(is_js_safe_int) {
                    return Err(ActionWireError::UnsafeJsInteger);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn decode_value(
    value: JsonValue,
    schema: Option<ValueSchema<'_>>,
) -> Result<UiValue, ActionWireError> {
    match schema.and_then(ValueSchema::ty) {
        Some(Type::Size | Type::Scalar(_, ValueKind::Length)) => return decode_length(value),
        Some(Type::TrackSize) => {
            if let JsonValue::String(text) = &value
                && crate::expr::valid_track_text(text)
            {
                return Ok(UiValue::from(text.as_str()));
            }
            return decode_length(value);
        }
        _ => {}
    }
    Ok(match value {
        JsonValue::Null => UiValue::Null,
        JsonValue::Bool(value) => UiValue::Bool(value),
        JsonValue::Integer(value) => UiValue::I64(value),
        JsonValue::Number(value) => UiValue::F64(value),
        JsonValue::String(value) => UiValue::from(value.as_str()),
        JsonValue::Array(values) => {
            let item = schema.and_then(ValueSchema::item);
            UiValue::List(
                values
                    .into_iter()
                    .map(|value| decode_value(value, item))
                    .collect::<Result<_, _>>()?,
            )
        }
        JsonValue::Object(mut fields) => {
            if schema.is_none_or(ValueSchema::recognizes_unsigned_tag)
                && let Some(value) = fields.remove("$u64")
            {
                if let JsonValue::String(value) = value
                    && fields.is_empty()
                    && let Some(value) = canonical_u64(&value)
                {
                    return Ok(UiValue::U64(value));
                }
                return Err(ActionWireError::InvalidValue);
            }
            let schema = schema.map(|schema| {
                schema.object(|tag| match fields.get(tag) {
                    Some(JsonValue::String(text)) => Some(text.as_str()),
                    _ => None,
                })
            });
            UiValue::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| {
                        let field = schema.and_then(|schema| schema.field(&key));
                        let value = decode_value(value, field)?;
                        Ok((key.into(), value))
                    })
                    .collect::<Result<UiObject, _>>()?
                    .into(),
            )
        }
    })
}

fn decode_length(value: JsonValue) -> Result<UiValue, ActionWireError> {
    let length = match value {
        JsonValue::Null => return Ok(UiValue::Null),
        JsonValue::String(text) => {
            return WireCodec::LengthText
                .decode_action(&UiValue::from(text.as_str()))
                .ok_or(ActionWireError::InvalidValue);
        }
        JsonValue::Integer(value) => {
            let px = value as f32;
            (px as i128 == i128::from(value)).then_some(Length::Px(px))
        }
        JsonValue::Number(value) => {
            let px = value as f32;
            (px.is_finite() && f64::from(px) == value).then_some(Length::Px(px))
        }
        _ => None,
    };
    length
        .map(UiValue::Length)
        .ok_or(ActionWireError::InvalidValue)
}

fn encode_value(
    value: &UiValue,
    schema: Option<ValueSchema<'_>>,
    output: &mut String,
    depth: usize,
    js_safe: bool,
) -> Result<(), ActionWireError> {
    if depth >= MAX_WIRE_DEPTH {
        return Err(ActionWireError::InvalidValue);
    }
    match value {
        UiValue::Null => output.push_str("null"),
        UiValue::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        UiValue::I64(value) => {
            if js_safe && !is_js_safe_int(*value) {
                return Err(ActionWireError::UnsafeJsInteger);
            }
            write!(output, "{value}").unwrap();
        }
        UiValue::F64(value) if value.is_finite() => write!(output, "{value:e}").unwrap(),
        UiValue::U64(value) if depth + 1 < MAX_WIRE_DEPTH => {
            write!(output, "{{\"$u64\":\"{value}\"}}").unwrap();
        }
        UiValue::Str(value) => quote(value, output),
        UiValue::Length(length)
            if matches!(
                schema.and_then(ValueSchema::ty),
                Some(Type::Size | Type::TrackSize | Type::Scalar(_, ValueKind::Length))
            ) =>
        {
            let text = length_text(*length).ok_or(ActionWireError::InvalidValue)?;
            quote(&text, output);
        }
        UiValue::List(values) => {
            let item = schema.and_then(ValueSchema::item);
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                encode_value(value, item, output, depth + 1, js_safe)?;
            }
            output.push(']');
        }
        UiValue::Object(fields)
            if !schema.is_none_or(ValueSchema::recognizes_unsigned_tag)
                || !fields.contains_key("$u64") =>
        {
            let schema =
                schema.map(|schema| schema.object(|tag| fields.get(tag).and_then(UiValue::as_str)));
            let mut fields = fields.iter().collect::<Vec<_>>();
            fields.sort_unstable_by(|(left, _), (right, _)| {
                left.encode_utf16().cmp(right.encode_utf16())
            });
            output.push('{');
            for (index, (key, value)) in fields.into_iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                quote(key, output);
                output.push(':');
                encode_value(
                    value,
                    schema.and_then(|schema| schema.field(key)),
                    output,
                    depth + 1,
                    js_safe,
                )?;
            }
            output.push('}');
        }
        _ => return Err(ActionWireError::InvalidValue),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::patch::test_support::{BlueprintFixture, arg, node, prop};

    fn module(types: Vec<crate::BlueprintNode>, actions: &[(&str, &str)]) -> Arc<CompiledModule> {
        let fixture = BlueprintFixture::default();
        let mut declarations = types;
        declarations.extend(
            actions
                .iter()
                .map(|&(name, ty)| fixture.typed(node("action", [arg(name)], []), ty)),
        );
        fixture.finish(declarations).compile(&[]).unwrap()
    }

    fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
        UiValue::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect::<UiObject>()
                .into(),
        )
    }

    #[test]
    fn round_trips_canonical_host_id_and_all_payload_states() {
        let mut interner = ActionInterner::default();
        let action = interner.intern("host.save");
        for (payload, wire) in [
            (None, r#"{"action":"host.save","payload":"absent"}"#),
            (
                Some(UiValue::Null),
                r#"{"action":"host.save","payload":{"value":null}}"#,
            ),
            (
                Some(UiValue::U64(u64::MAX)),
                r#"{"action":"host.save","payload":{"value":{"$u64":"18446744073709551615"}}}"#,
            ),
        ] {
            let envelope = ActionWireEnvelope::from_action(&interner, action, payload).unwrap();
            assert_eq!(envelope.to_json().unwrap(), wire);
            assert_eq!(ActionWireEnvelope::from_json(wire).unwrap(), envelope);
        }
        for malformed in [
            r#"{"action":"host.save","payload":null}"#,
            r#"{"action":"host.save"}"#,
            r#"{"action":"host.save","payload":{"value":null,"value":1}}"#,
            r#"{"action":"host.save","payload":{"value":{"$u64":"01"}}}"#,
            r#"{"action":"host.save","payload":{"value":null,"extra":1}}"#,
        ] {
            assert!(ActionWireEnvelope::from_json(malformed).is_err());
        }
    }

    #[test]
    fn typed_maps_keep_business_keys_even_when_the_object_looks_like_an_unsigned_tag() {
        let module = module(
            vec![],
            &[("host.text", "Map<String>"), ("host.int", "Map<Int>")],
        );
        for (action, payload, json) in [
            (
                "host.text",
                object([("$u64", "18446744073709551615".into())]),
                r#"{"action":"host.text","payload":{"value":{"$u64":"18446744073709551615"}}}"#,
            ),
            (
                "host.text",
                object([("$u64", "01".into()), ("other", "text".into())]),
                r#"{"action":"host.text","payload":{"value":{"$u64":"01","other":"text"}}}"#,
            ),
            (
                "host.int",
                object([
                    ("$u64", UiValue::I64(i64::MIN)),
                    ("other", UiValue::I64(i64::MAX)),
                ]),
                r#"{"action":"host.int","payload":{"value":{"$u64":-9223372036854775808,"other":9223372036854775807}}}"#,
            ),
        ] {
            let expected = ActionWireEnvelope {
                action: action.into(),
                payload: ActionWirePayload::Payload(payload),
            };
            assert_eq!(
                ActionWireEnvelope::from_json_with_schema(json, &module).unwrap(),
                expected,
            );
            assert_eq!(expected.to_json_with_schema(&module).unwrap(), json);
        }
        for json in [
            r#"{"action":"host.text","payload":{"value":{"$u64":1}}}"#,
            r#"{"action":"host.text","payload":{"value":{"$u64":"x","$u64":"y"}}}"#,
            r#"{"action":"host.int","payload":{"value":{"$u64":"1"}}}"#,
            r#"{"action":"host.int","payload":{"value":{"$u64":1.0}}}"#,
            r#"{"action":"host.int","payload":{"value":{"$u64":9223372036854775808}}}"#,
            r#"{"action":"host.int","payload":{"value":[1]}}"#,
            r#"{"action":"host.int","payload":{"value":null}}"#,
        ] {
            assert!(
                ActionWireEnvelope::from_json_with_schema(json, &module).is_err(),
                "{json}",
            );
        }
        let invalid = ActionWireEnvelope {
            action: "host.text".into(),
            payload: ActionWirePayload::Payload(object([("$u64", UiValue::U64(1))])),
        };
        assert!(matches!(
            invalid.to_json_with_schema(&module),
            Err(ActionWireError::InvalidValue),
        ));
    }

    #[test]
    fn linked_wire_schema_reaches_maps_inside_records_lists_and_enum_payloads() {
        let member = |name, ty| node("@member", [arg(name), prop("@type", ty)], []);
        let module = module(
            vec![
                node(
                    "@struct",
                    [arg("Data")],
                    [
                        member("counts", "Map<u64?>"),
                        member("metadata", "Map<Value>"),
                    ],
                ),
                node("@enum", [arg("Update")], [member("Delta", "List<Data>")]),
            ],
            &[("update", "Update")],
        );
        let json = r#"{"action":"update","payload":{"value":{"Delta":[{"counts":{"$u64":{"$u64":"18446744073709551615"},"missing":null},"metadata":{"$u64":"01","dynamic":{"$u64":"0"}}}]}}}"#;
        let envelope = ActionWireEnvelope::from_json_with_schema(json, &module).unwrap();
        assert_eq!(
            envelope.payload,
            ActionWirePayload::Payload(object([(
                "Delta",
                UiValue::List(
                    [object([
                        (
                            "counts",
                            object([("$u64", UiValue::U64(u64::MAX)), ("missing", UiValue::Null)]),
                        ),
                        (
                            "metadata",
                            object([("$u64", "01".into()), ("dynamic", UiValue::U64(0))]),
                        ),
                    ])]
                    .into(),
                ),
            )])),
        );
        assert_eq!(envelope.to_json_with_schema(&module).unwrap(), json);
    }

    #[test]
    fn only_canonical_unsigned_wrappers_are_valid_in_dynamic_and_unsigned_positions() {
        let module = module(vec![], &[("dynamic", "Value"), ("unsigned", "u64?")]);
        for wrapped in [
            r#"{"$u64":"01"}"#,
            r#"{"$u64":"+1"}"#,
            r#"{"$u64":"18446744073709551616"}"#,
            r#"{"$u64":1}"#,
            r#"{"$u64":"1","other":0}"#,
        ] {
            for (action, value) in [
                ("unsigned", wrapped.to_owned()),
                ("dynamic", format!("[{wrapped}]")),
            ] {
                let json = format!(r#"{{"action":"{action}","payload":{{"value":{value}}}}}"#);
                assert!(
                    ActionWireEnvelope::from_json_with_schema(&json, &module).is_err(),
                    "{json}",
                );
                assert!(ActionWireEnvelope::from_json(&json).is_err(), "{json}");
            }
        }
        for (action, value, payload) in [
            (
                "unsigned",
                r#"{"$u64":"18446744073709551615"}"#,
                UiValue::U64(u64::MAX),
            ),
            ("unsigned", "null", UiValue::Null),
            (
                "dynamic",
                r#"[{"$u64":"1"}]"#,
                UiValue::List([UiValue::U64(1)].into()),
            ),
        ] {
            let json = format!(r#"{{"action":"{action}","payload":{{"value":{value}}}}}"#);
            let expected = ActionWireEnvelope {
                action: action.into(),
                payload: ActionWirePayload::Payload(payload),
            };
            assert_eq!(
                ActionWireEnvelope::from_json_with_schema(&json, &module).unwrap(),
                expected,
            );
            assert_eq!(expected.to_json_with_schema(&module).unwrap(), json);
        }
        let forged = ActionWireEnvelope {
            action: "dynamic".into(),
            payload: ActionWirePayload::Payload(UiValue::List(
                [object([("$u64", "1".into())])].into(),
            )),
        };
        assert!(matches!(
            forged.to_json_with_schema(&module),
            Err(ActionWireError::InvalidValue),
        ));
        assert!(matches!(
            forged.to_json(),
            Err(ActionWireError::InvalidValue)
        ));
        for invalid in [
            r#"{"action":"unsigned","payload":{"value":1}}"#,
            r#"{"action":"unsigned","payload":"absent"}"#,
        ] {
            assert!(ActionWireEnvelope::from_json_with_schema(invalid, &module).is_err());
        }
    }

    #[test]
    fn length_text_round_trips_every_portable_length_variant() {
        for (length, text) in [
            (Length::Auto, "auto"),
            (Length::MinContent, "min-content"),
            (Length::MaxContent, "max-content"),
            (Length::Px(10.25), "10.25px"),
            (Length::Percent(37.5), "37.5%"),
            (Length::Vw(3.0), "3vw"),
            (Length::Vh(3.0), "3vh"),
            (Length::Vmin(3.0), "3vmin"),
            (Length::Vmax(3.0), "3vmax"),
            (Length::Rem(3.0), "3rem"),
            (Length::SafeInset(SafeEdge::Top, 0.0), "safe-top+0"),
            (Length::SafeInset(SafeEdge::InlineEnd, -0.5), "safe-end-0.5"),
        ] {
            let logical = UiValue::Length(length);
            let encoded =
                ActionWireEnvelope::encode_payload_with_codec("length-text", logical).unwrap();
            assert_eq!(encoded.as_str(), Some(text));
            assert_eq!(
                ActionWireEnvelope::decode_payload_with_codec("length-text", &encoded),
                Some(UiValue::Length(length)),
            );
        }
        assert!(
            ActionWireEnvelope::encode_payload_with_codec(
                "length-text",
                UiValue::Length(Length::Px(f32::INFINITY)),
            )
            .is_none(),
        );
    }
}
