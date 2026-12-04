use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use fret_syntax::{SyntaxElement, SyntaxKind as Syntax, SyntaxNode};
use smol_str::SmolStr;

use crate::{
    ActionId, ActionInterner, UiValue, ValueKind,
    blueprint::{Parsed, invalid},
    patch::CustomTagSpec,
    schema::TypeDescriptor,
    schema::canonical_json::{JsonValue, canonical_u64, parse_json, quote},
};

const MAX_WIRE_DEPTH: usize = 126;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeCodec {
    MaterialId,
    LengthText,
    LogicalPx,
    FilterText,
}

impl NativeCodec {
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
        use fret_core::layout::Length;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionWirePayload {
    NoPayload,
    Payload(UiValue),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NativeActionSignature {
    payload: Option<PayloadType>,
    codec: Option<NativeCodec>,
    records: BTreeMap<SmolStr, Vec<RecordField>>,
}

#[derive(Debug, PartialEq, Eq)]
struct PayloadType {
    kind: PayloadKind,
    nullable: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum PayloadKind {
    Scalar(SmolStr, ValueKind),
    Value,
    RowKey,
    Enum(BTreeSet<SmolStr>),
    List(Box<PayloadType>),
    Map(Box<PayloadType>),
    Record(SmolStr),
    Action(Option<Box<PayloadType>>),
}

#[derive(Debug, PartialEq, Eq)]
struct RecordField {
    name: SmolStr,
    ty: PayloadType,
    required: bool,
}

impl PayloadType {
    fn parse(source: &str) -> Result<Self, &'static str> {
        let parse = fret_syntax::parse_type(source);
        if !parse.diagnostics().is_empty() {
            return Err("invalid Native action payload type");
        }
        let ty = parse
            .root()
            .children()
            .find(|node| node.kind() == Syntax::TypeExpr)
            .ok_or("missing Native action payload type")?;
        Self::lower(&ty)
    }

    fn lower(ty: &SyntaxNode) -> Result<Self, &'static str> {
        let name: SmolStr = ty
            .children()
            .find(|node| node.kind() == Syntax::Name)
            .ok_or("missing action payload type name")?
            .children_with_tokens()
            .filter_map(|element| match element {
                SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
                _ => None,
            })
            .fold(String::new(), |mut name, token| {
                name.push_str(token.text());
                name
            })
            .into();
        let mut nullable = false;
        let mut arguments = Vec::new();
        let mut choices = BTreeSet::new();
        for element in ty.children_with_tokens() {
            match element {
                SyntaxElement::Node(child) if child.kind() == Syntax::TypeExpr => {
                    arguments.push(child);
                }
                SyntaxElement::Token(token) => match token.kind() {
                    Syntax::Question => nullable = true,
                    Syntax::String | Syntax::Raw => {
                        let choice = crate::expr::decode_native_string(&token)
                            .map_err(|_| "invalid action enum value")?;
                        if !choices.insert(choice.into()) {
                            return Err("duplicate action enum value");
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        let kind = match (name.as_str(), arguments.as_slice(), choices.is_empty()) {
            ("List", [item], true) => PayloadKind::List(Box::new(Self::lower(item)?)),
            ("Map", [item], true) => PayloadKind::Map(Box::new(Self::lower(item)?)),
            ("Enum", [], false) => PayloadKind::Enum(choices),
            ("Action", [payload], true) => {
                PayloadKind::Action(Some(Box::new(Self::lower(payload)?)))
            }
            ("Action", [], true) => PayloadKind::Action(None),
            ("Value" | "Any", [], true) => PayloadKind::Value,
            ("RowKey", [], true) => PayloadKind::RowKey,
            ("List" | "Map" | "Enum", _, _) => return Err("invalid action payload type arguments"),
            (_, [], true) => {
                let scalar = match name.as_str() {
                    "Null" => "null".into(),
                    "Object" => "object".into(),
                    "Asset" => "string".into(),
                    "I64" => "int".into(),
                    "U64" => "u64".into(),
                    "F64" => "float".into(),
                    _ => crate::native::value_type(&name),
                };
                if scalar == "object" && name != "Object" {
                    PayloadKind::Record(name)
                } else {
                    PayloadKind::Scalar(
                        name,
                        ValueKind::named(&scalar).ok_or("invalid action payload scalar type")?,
                    )
                }
            }
            _ => return Err("invalid action payload type arguments"),
        };
        Ok(Self { kind, nullable })
    }

    fn resolve_records(
        &self,
        descriptors: &[TypeDescriptor],
        records: &mut BTreeMap<SmolStr, Vec<RecordField>>,
        depth: usize,
    ) -> Result<(), &'static str> {
        if depth >= MAX_WIRE_DEPTH {
            return Err("action payload type depth exceeded");
        }
        match &self.kind {
            PayloadKind::List(item) | PayloadKind::Map(item) | PayloadKind::Action(Some(item)) => {
                item.resolve_records(descriptors, records, depth + 1)?;
            }
            PayloadKind::Record(name) if !records.contains_key(name) => {
                let mut matches = descriptors.iter().filter(|entry| entry.id == name.as_str());
                let record = matches.next().ok_or("unknown action payload record type")?;
                if matches.any(|other| other != record) {
                    return Err("conflicting action payload record descriptors");
                }
                records.insert(name.clone(), Vec::new());
                let mut fields = Vec::with_capacity(record.fields.len());
                for field in &record.fields {
                    let mut ty = if field.kind == "List" {
                        Self {
                            kind: PayloadKind::Scalar("List".into(), ValueKind::List),
                            nullable: false,
                        }
                    } else {
                        Self::parse(&field.kind)?
                    };
                    ty.nullable |= field.nullable;
                    ty.resolve_records(descriptors, records, depth + 1)?;
                    fields.push(RecordField {
                        name: field.key.as_str().into(),
                        ty,
                        required: field.required,
                    });
                }
                records.insert(name.clone(), fields);
            }
            _ => {}
        }
        Ok(())
    }

    fn uses_records(&self) -> bool {
        match &self.kind {
            PayloadKind::Record(_) => true,
            PayloadKind::List(item) | PayloadKind::Map(item) | PayloadKind::Action(Some(item)) => {
                item.uses_records()
            }
            _ => false,
        }
    }

    fn accepts_kind(&self, actual: ValueKind) -> bool {
        if actual == ValueKind::Null {
            return self.nullable || matches!(self.kind, PayloadKind::Scalar(_, ValueKind::Null));
        }
        match self.kind {
            PayloadKind::Scalar(_, expected) => {
                actual == expected || expected == ValueKind::F64 && actual == ValueKind::I64
            }
            PayloadKind::Action(_) | PayloadKind::Enum(_) => actual == ValueKind::Str,
            PayloadKind::RowKey => {
                matches!(actual, ValueKind::Str | ValueKind::I64 | ValueKind::U64)
            }
            PayloadKind::List(_) => actual == ValueKind::List,
            PayloadKind::Map(_) | PayloadKind::Record(_) => actual == ValueKind::Object,
            PayloadKind::Value => true,
        }
    }

    fn accepts(
        &self,
        value: &UiValue,
        records: &BTreeMap<SmolStr, Vec<RecordField>>,
        depth: usize,
    ) -> bool {
        if depth >= MAX_WIRE_DEPTH || !self.accepts_kind(value.into()) {
            return false;
        }
        if *value == UiValue::Null {
            return true;
        }
        match (&self.kind, value) {
            (PayloadKind::List(item), UiValue::List(values)) => values
                .iter()
                .all(|value| item.accepts(value, records, depth + 1)),
            (PayloadKind::Map(item), UiValue::Object(values)) => values
                .iter()
                .all(|(key, value)| key != "$u64" && item.accepts(value, records, depth + 1)),
            (PayloadKind::Record(name), UiValue::Object(values)) => {
                records.get(name).is_some_and(|fields| {
                    fields.iter().all(|field| {
                        values.get(&field.name).map_or(!field.required, |value| {
                            field.ty.accepts(value, records, depth + 1)
                        })
                    }) && values
                        .keys()
                        .all(|key| key != "$u64" && fields.iter().any(|field| &field.name == key))
                })
            }
            (PayloadKind::Enum(choices), UiValue::Str(value)) => choices.contains(value.as_ref()),
            (PayloadKind::Scalar(_, ValueKind::F64), UiValue::I64(value)) => {
                value.unsigned_abs() <= 1 << 53
            }
            (PayloadKind::Value, _)
            | (PayloadKind::Scalar(_, ValueKind::List | ValueKind::Object), _) => {
                valid_dynamic_payload(value, depth)
            }
            _ => crate::value::value_is_finite(value),
        }
    }
}

fn valid_dynamic_payload(value: &UiValue, depth: usize) -> bool {
    depth < MAX_WIRE_DEPTH
        && match value {
            UiValue::List(values) => values
                .iter()
                .all(|value| valid_dynamic_payload(value, depth + 1)),
            UiValue::Object(fields) => fields
                .iter()
                .all(|(key, value)| key != "$u64" && valid_dynamic_payload(value, depth + 1)),
            UiValue::Null
            | UiValue::Bool(_)
            | UiValue::I64(_)
            | UiValue::U64(_)
            | UiValue::Str(_) => true,
            UiValue::F64(value) => value.is_finite(),
            _ => false,
        }
}

impl NativeActionSignature {
    pub(crate) fn from_syntax(
        payload: Option<&SyntaxNode>,
        codec: Option<&str>,
    ) -> Result<Self, &'static str> {
        Self::new(payload.map(PayloadType::lower).transpose()?, codec)
    }

    pub(crate) fn from_node(node: &crate::BlueprintNode, tags: &[CustomTagSpec]) -> Parsed<Self> {
        let make = || {
            let payload = node.text("@payload").map(PayloadType::parse).transpose()?;
            let mut signature = Self::new(payload, node.text("@codec"))?;
            if let Some(ty) = signature.payload.as_ref().filter(|ty| ty.uses_records()) {
                let descriptors = tags
                    .iter()
                    .filter_map(CustomTagSpec::authoring_descriptor)
                    .flat_map(|tag| tag.types)
                    .collect::<Vec<_>>();
                ty.resolve_records(&descriptors, &mut signature.records, 0)?;
            }
            Ok::<_, &'static str>(signature)
        };
        make().map_err(|message| invalid(node.span, message))
    }

    fn new(payload: Option<PayloadType>, codec: Option<&str>) -> Result<Self, &'static str> {
        let codec = codec
            .map(|name| NativeCodec::named(name).ok_or("unknown Native codec"))
            .transpose()?;
        if let Some(codec) = codec
            && !matches!(&payload, Some(PayloadType { kind: PayloadKind::Scalar(_, kind), .. }) if *kind == codec.kind())
        {
            return Err("Native codec is incompatible with the declared type");
        }
        Ok(Self {
            payload,
            codec,
            records: BTreeMap::new(),
        })
    }

    pub(crate) fn accepts(&self, value: Option<&UiValue>) -> bool {
        match (&self.payload, value) {
            (None, None) => true,
            (Some(ty), Some(value)) => match self.codec {
                Some(codec) if *value != UiValue::Null => codec.decode(value).is_some(),
                _ => ty.accepts(value, &self.records, 0),
            },
            _ => false,
        }
    }

    pub(crate) fn accepts_arity(&self, supplied: bool) -> bool {
        self.payload.is_some() == supplied
    }

    pub(crate) fn accepts_kind(&self, actual: ValueKind) -> bool {
        let Some(payload) = &self.payload else {
            return false;
        };
        if actual == ValueKind::Null {
            return payload.accepts_kind(actual);
        }
        match self.codec {
            Some(NativeCodec::MaterialId) => matches!(actual, ValueKind::I64 | ValueKind::U64),
            Some(NativeCodec::LengthText) => matches!(actual, ValueKind::Str | ValueKind::Length),
            Some(NativeCodec::LogicalPx) => matches!(
                actual,
                ValueKind::I64 | ValueKind::U64 | ValueKind::F64 | ValueKind::Length
            ),
            Some(NativeCodec::FilterText) => actual == ValueKind::Str,
            None => payload.accepts_kind(actual),
        }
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
    #[error("{0}")]
    Json(String),
}

impl ActionWireEnvelope {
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

    pub fn from_json(source: &str) -> Result<Self, ActionWireError> {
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
        let payload = match payload {
            Some(JsonValue::String(kind)) if kind == "absent" => ActionWirePayload::NoPayload,
            Some(JsonValue::Object(mut fields)) if fields.len() == 1 => {
                ActionWirePayload::Payload(decode_value(
                    fields
                        .remove("value")
                        .ok_or(ActionWireError::InvalidEnvelope)?,
                )?)
            }
            _ => return Err(ActionWireError::InvalidEnvelope),
        };
        Ok(Self { action, payload })
    }

    pub fn to_json(&self) -> Result<String, ActionWireError> {
        if self.action.is_empty() {
            return Err(ActionWireError::InvalidEnvelope);
        }
        let mut output = String::from("{\"action\":");
        quote(&self.action, &mut output);
        output.push_str(",\"payload\":");
        match &self.payload {
            ActionWirePayload::NoPayload => output.push_str("\"absent\""),
            ActionWirePayload::Payload(value) => {
                output.push_str("{\"value\":");
                encode_value(value, &mut output, 0)?;
                output.push('}');
            }
        }
        output.push('}');
        Ok(output)
    }
}

fn decode_value(value: JsonValue) -> Result<UiValue, ActionWireError> {
    Ok(match value {
        JsonValue::Null => UiValue::Null,
        JsonValue::Bool(value) => UiValue::Bool(value),
        JsonValue::Integer(value) => UiValue::I64(value),
        JsonValue::Number(value) => UiValue::F64(value),
        JsonValue::String(value) => UiValue::from(value.as_str()),
        JsonValue::Array(values) => UiValue::List(
            values
                .into_iter()
                .map(decode_value)
                .collect::<Result<_, _>>()?,
        ),
        JsonValue::Object(mut fields) => {
            if let Some(value) = fields.remove("$u64") {
                if let JsonValue::String(value) = value
                    && fields.is_empty()
                    && let Some(value) = canonical_u64(&value)
                {
                    return Ok(UiValue::U64(value));
                }
                return Err(ActionWireError::InvalidValue);
            }
            UiValue::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| Ok((key.into(), decode_value(value)?)))
                    .collect::<Result<std::collections::BTreeMap<_, _>, _>>()?
                    .into(),
            )
        }
    })
}

fn encode_value(value: &UiValue, output: &mut String, depth: usize) -> Result<(), ActionWireError> {
    if depth >= MAX_WIRE_DEPTH {
        return Err(ActionWireError::InvalidValue);
    }
    match value {
        UiValue::Null => output.push_str("null"),
        UiValue::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        UiValue::I64(value) => write!(output, "{value}").unwrap(),
        UiValue::F64(value) if value.is_finite() => write!(output, "{value:e}").unwrap(),
        UiValue::U64(value) => write!(output, "{{\"$u64\":\"{value}\"}}").unwrap(),
        UiValue::Str(value) => quote(value, output),
        UiValue::List(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                encode_value(value, output, depth + 1)?;
            }
            output.push(']');
        }
        UiValue::Object(fields) if !fields.contains_key("$u64") => {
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
                encode_value(value, output, depth + 1)?;
            }
            output.push('}');
        }
        _ => return Err(ActionWireError::InvalidValue),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
