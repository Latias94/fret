use std::fmt::Write;

use crate::{
    ActionId, ActionInterner, UiValue,
    schema::canonical_json::{JsonValue, canonical_u64, parse_json, quote},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionWirePayload {
    NoPayload,
    Payload(UiValue),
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
    if depth >= 126 {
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
