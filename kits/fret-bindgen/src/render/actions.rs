use std::fmt::Write;

use super::{ActionHandle, COPY, DEAD_CODE, Name, Offsets, begin_impl, record};
use crate::types::payload::{Payload, decode_fields, encode_fields, field_pattern};

const INVALID: &str = "::fret_data::ActionWireError::InvalidValue";

pub(super) fn render(out: &mut String, actions: &[ActionHandle], offsets: &mut Offsets) {
    let derives = if actions
        .iter()
        .any(|action| !matches!(action.payload, Payload::Unit))
    {
        "#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::cmp::PartialEq)]\n"
    } else {
        "#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::cmp::PartialEq, ::core::cmp::Eq)]\n"
    };
    let _ = writeln!(out, "\n{DEAD_CODE}{derives}pub enum Action {{");
    for action in actions {
        action.name.attributes.render(out, "    ");
        record(out, offsets, &action.name.origins, &action.variant);
        action.payload.render_variant(out, &action.variant);
    }
    out.push_str("}\n");
    render_wire(out, actions);
    render_interner(out, actions);
}

fn render_interner(out: &mut String, actions: &[ActionHandle]) {
    let _ = writeln!(out, "\n{DEAD_CODE}{COPY}pub struct Actions {{");
    for action in actions {
        action.name.attributes.render(out, "    ");
        let _ = writeln!(out, "    pub {}: ::fret_data::ActionId,", action.name.ident);
    }
    out.push_str("}\n");
    begin_impl(
        out,
        "Actions",
        actions.iter().map(|action| &action.name),
        None,
    );
    let store = if actions.is_empty() {
        "_store"
    } else {
        "store"
    };
    let _ = writeln!(
        out,
        "    pub fn intern({store}: &mut ::fret_data::DataStore) -> Self {{"
    );
    if actions.is_empty() {
        out.push_str("        Self {}\n");
    } else {
        out.push_str("        let interner = store.action_interner_mut();\n        Self {\n");
        for action in actions {
            let Name {
                ident, constant, ..
            } = &action.name;
            let _ = writeln!(
                out,
                "            {ident}: interner.intern(Self::{constant}),"
            );
        }
        out.push_str("        }\n");
    }
    out.push_str(r#"    }

    pub fn decode(&self, id: ::fret_data::ActionId) -> ::core::option::Option<Action> {
        self.decode_payload(id, None)
    }

    pub fn decode_payload(&self, id: ::fret_data::ActionId, payload: ::core::option::Option<&::fret_data::UiValue>) -> ::core::option::Option<Action> {
        Action::decode(self.name(id)?, payload).ok()
    }

"#);
    let id = if actions.is_empty() { "_id" } else { "id" };
    let _ = writeln!(
        out,
        "    fn name(&self, {id}: ::fret_data::ActionId) -> ::core::option::Option<&'static str> {{"
    );
    for action in actions {
        let Name {
            ident, constant, ..
        } = &action.name;
        let _ = writeln!(
            out,
            "        if id == self.{ident} {{ return Some(Self::{constant}); }}"
        );
    }
    out.push_str("        None\n    }\n}\n");
}

fn render_wire(out: &mut String, actions: &[ActionHandle]) {
    let payload = if actions.is_empty() {
        "_payload"
    } else {
        "payload"
    };
    let named = actions
        .iter()
        .filter(|action| matches!(action.payload, Payload::NamedFields(_)))
        .map(|action| format!("Actions::{}", action.name.constant))
        .collect::<Vec<_>>();
    let _ = write!(
        out,
        r#"
{DEAD_CODE}impl Action {{
    /// Reads the original JSON with the linked schema, then dispatches the typed action.
    pub fn from_json(source: &str, module: &::fret_data::patch::CompiledModule) -> ::core::result::Result<Self, ::fret_data::ActionWireError> {{
        Self::from_envelope(&::fret_data::ActionWireEnvelope::from_json_with_schema(source, module)?)
    }}

    /// Applies the JavaScript safe integer limit before typed dispatch.
    pub fn from_js_safe_json(source: &str, module: &::fret_data::patch::CompiledModule) -> ::core::result::Result<Self, ::fret_data::ActionWireError> {{
        Self::from_envelope(&::fret_data::ActionWireEnvelope::from_js_safe_json_with_schema(source, module)?)
    }}

    /// Decodes a known host action with its declared payload contract.
    pub fn from_envelope(envelope: &::fret_data::ActionWireEnvelope) -> ::core::result::Result<Self, ::fret_data::ActionWireError> {{
"#
    );
    if named.is_empty() {
        out.push_str(r#"        let payload = match &envelope.payload {
            ::fret_data::ActionWirePayload::NoPayload => None,
            ::fret_data::ActionWirePayload::Payload(value) => Some(value),
            ::fret_data::ActionWirePayload::Fields(_) => return Err(::fret_data::ActionWireError::InvalidValue),
        };
"#);
    } else {
        let named = named.join(" | ");
        let _ = writeln!(
            out,
            r#"        let named = matches!(envelope.action.as_str(), {named});
        let payload = match &envelope.payload {{
            ::fret_data::ActionWirePayload::NoPayload => None,
            ::fret_data::ActionWirePayload::Payload(value) if !named => Some(value),
            ::fret_data::ActionWirePayload::Fields(fields) if named => {{
                let value = ::fret_data::UiValue::Object(::std::sync::Arc::clone(fields));
                return Self::decode(&envelope.action, Some(&value));
            }}
            _ => return Err({INVALID}),
        }};"#
        );
    }
    let _ = writeln!(
        out,
        r#"        Self::decode(&envelope.action, payload)
    }}

    fn decode(name: &str, {payload}: ::core::option::Option<&::fret_data::UiValue>) -> ::core::result::Result<Self, ::fret_data::ActionWireError> {{"#
    );
    if actions.is_empty() {
        out.push_str(
            "        let _ = name;\n        Err(::fret_data::ActionWireError::UnknownAction)\n",
        );
    } else {
        out.push_str("        match name {\n");
        for action in actions {
            let Name { constant, .. } = &action.name;
            let variant = &action.variant;
            match &action.payload {
                Payload::Tuple { ty: codec, .. } => {
                    let decode = codec.decode();
                    let decode = if let Some(wire) = &action.wire_codec {
                        format!(
                            "|value| ::fret_data::ActionWireEnvelope::decode_payload_with_codec({wire:?}, value).as_ref().and_then({decode})"
                        )
                    } else {
                        decode
                    };
                    let _ = writeln!(
                        out,
                        "            Actions::{constant} => payload.and_then({decode}).map(Self::{variant}).ok_or(::fret_data::ActionWireError::InvalidValue),",
                    );
                }
                Payload::Unit => {
                    let _ = writeln!(
                        out,
                        "            Actions::{constant} => payload.is_none().then_some(Self::{variant}).ok_or(::fret_data::ActionWireError::InvalidValue),"
                    );
                }
                Payload::NamedFields(fields) => {
                    let _ = writeln!(
                        out,
                        "            Actions::{constant} => payload.and_then(|value| {{"
                    );
                    decode_fields(out, fields, &format!("Self::{variant}"), "                ");
                    let _ = writeln!(out, "            }}).ok_or({INVALID}),");
                }
            }
        }
        out.push_str(
            "            _ => Err(::fret_data::ActionWireError::UnknownAction),\n        }\n",
        );
    }
    out.push_str(r#"    }

    pub fn into_envelope(self) -> ::core::result::Result<::fret_data::ActionWireEnvelope, ::fret_data::ActionWireError> {
"#);
    if actions.is_empty() {
        out.push_str("        match self {}\n");
    } else {
        out.push_str("        let (action, payload) = match self {\n");
        for action in actions {
            let Name { constant, .. } = &action.name;
            let variant = &action.variant;
            match &action.payload {
                Payload::Tuple { ty: codec, .. } => {
                    let mut encode = format!("{}(value)", codec.encode());
                    if let Some(wire) = &action.wire_codec {
                        let _ = write!(
                            encode,
                            ".and_then(|value| ::fret_data::ActionWireEnvelope::encode_payload_with_codec({wire:?}, value))"
                        );
                    }
                    let _ = writeln!(
                        out,
                        "            Self::{variant}(value) => (Actions::{constant}, ::fret_data::ActionWirePayload::Payload({encode}.ok_or(::fret_data::ActionWireError::InvalidValue)?)),",
                    );
                }
                Payload::Unit => {
                    let _ = writeln!(
                        out,
                        "            Self::{variant} => (Actions::{constant}, ::fret_data::ActionWirePayload::NoPayload),"
                    );
                }
                Payload::NamedFields(fields) => {
                    let pattern = field_pattern(fields);
                    let _ = writeln!(out, "            Self::{variant} {pattern} => {{");
                    encode_fields(
                        out,
                        fields,
                        "                ",
                        &format!(".ok_or({INVALID})?"),
                    );
                    let _ = writeln!(
                        out,
                        "                (Actions::{constant}, ::fret_data::ActionWirePayload::Fields(fields.into()))\n            }},"
                    );
                }
            }
        }
        out.push_str("        };\n        Ok(::fret_data::ActionWireEnvelope { action: action.into(), payload })\n");
    }
    out.push_str("    }\n}\n");
}
