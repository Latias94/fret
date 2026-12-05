use std::collections::BTreeMap;

use serde::de::{self, IntoDeserializer};

use super::Error;

#[derive(Clone)]
pub(crate) enum JsonValue {
    Null,
    Bool(bool),
    Integer(i64),
    Number(f64),
    String(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

pub(crate) fn parse_json(source: &str) -> Result<JsonValue, Error> {
    parse(source, false)
}

pub(in crate::schema) fn parse_descriptor_json(source: &str) -> Result<JsonValue, Error> {
    parse(source, true)
}

fn parse(source: &str, preserve_signed: bool) -> Result<JsonValue, Error> {
    let mut parser = Parser {
        chars: source.chars().peekable(),
        preserve_signed,
    };
    let value = parser.value(0)?;
    parser.space();
    if parser.chars.next().is_some() {
        return Err(Error("trailing JSON data".into()));
    }
    Ok(value)
}

struct Parser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    preserve_signed: bool,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self
            .chars
            .next_if(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n'))
            .is_some()
        {}
    }

    fn malformed() -> Error {
        Error("malformed JSON".into())
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, Error> {
        if depth >= 128 {
            return Err(Error("JSON nesting limit exceeded".into()));
        }
        self.space();
        Ok(match self.chars.next().ok_or_else(Self::malformed)? {
            'n' => {
                self.literal("ull")?;
                JsonValue::Null
            }
            't' => {
                self.literal("rue")?;
                JsonValue::Bool(true)
            }
            'f' => {
                self.literal("alse")?;
                JsonValue::Bool(false)
            }
            '"' => JsonValue::String(self.string()?),
            '[' => {
                let mut values = Vec::new();
                self.space();
                if self.chars.next_if_eq(&']').is_none() {
                    loop {
                        values.push(self.value(depth + 1)?);
                        if !self.more(']')? {
                            break;
                        }
                    }
                }
                JsonValue::Array(values)
            }
            '{' => {
                let mut fields = BTreeMap::new();
                self.space();
                if self.chars.next_if_eq(&'}').is_none() {
                    loop {
                        self.space();
                        self.literal("\"")?;
                        let key = self.string()?;
                        self.space();
                        self.literal(":")?;
                        let value = self.value(depth + 1)?;
                        if fields.insert(key, value).is_some() {
                            return Err(Error("duplicate JSON object member".into()));
                        }
                        if !self.more('}')? {
                            break;
                        }
                    }
                }
                JsonValue::Object(fields)
            }
            first @ ('-' | '0'..='9') => return self.number(first),
            _ => return Err(Self::malformed()),
        })
    }

    fn literal(&mut self, text: &str) -> Result<(), Error> {
        for ch in text.chars() {
            self.chars.next_if_eq(&ch).ok_or_else(Self::malformed)?;
        }
        Ok(())
    }

    fn more(&mut self, end: char) -> Result<bool, Error> {
        self.space();
        match self.chars.next() {
            Some(',') => Ok(true),
            Some(ch) if ch == end => Ok(false),
            _ => Err(Self::malformed()),
        }
    }

    fn string(&mut self) -> Result<String, Error> {
        let mut output = String::new();
        loop {
            output.push(match self.chars.next().ok_or_else(Self::malformed)? {
                '"' => return Ok(output),
                '\\' => match self.chars.next().ok_or_else(Self::malformed)? {
                    ch @ ('"' | '\\' | '/') => ch,
                    'b' => '\u{0008}',
                    'f' => '\u{000c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => self.unicode()?,
                    _ => return Err(Self::malformed()),
                },
                '\0'..='\u{001f}' => return Err(Self::malformed()),
                ch => ch,
            });
        }
    }

    fn hex_quad(&mut self) -> Result<u32, Error> {
        (0..4).try_fold(0, |value, _| {
            let digit = self.chars.next().and_then(|ch| ch.to_digit(16));
            Ok(value * 16 + digit.ok_or_else(Self::malformed)?)
        })
    }

    fn unicode(&mut self) -> Result<char, Error> {
        let first = self.hex_quad()?;
        let scalar = if (0xd800..=0xdbff).contains(&first) {
            self.literal("\\u")?;
            let second = self.hex_quad()?;
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err(Self::malformed());
            }
            0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
        } else {
            first
        };
        char::from_u32(scalar).ok_or_else(Self::malformed)
    }

    fn number(&mut self, first: char) -> Result<JsonValue, Error> {
        let mut number = String::from(first);
        let digit = if first == '-' {
            let digit = self
                .chars
                .next_if(char::is_ascii_digit)
                .ok_or_else(Self::malformed)?;
            number.push(digit);
            digit
        } else {
            first
        };
        if digit != '0' {
            while let Some(digit) = self.chars.next_if(char::is_ascii_digit) {
                number.push(digit);
            }
        }
        if self.chars.next_if_eq(&'.').is_some() {
            number.push('.');
            self.digits(&mut number)?;
        }
        if let Some(exponent) = self.chars.next_if(|ch| matches!(ch, 'e' | 'E')) {
            number.push(exponent);
            number.extend(self.chars.next_if(|ch| matches!(ch, '+' | '-')));
            self.digits(&mut number)?;
        }
        if let Ok(integer) = number.parse::<i64>() {
            return Ok(JsonValue::Integer(integer));
        }
        if self.preserve_signed && !number.contains(['.', 'e', 'E']) {
            // Large numbers can be valid JCS binary64 values, but their plain
            // integer spelling cannot be mistaken for a signed wire integer.
            let float = number.parse::<f64>().map_err(|_| Self::malformed())?;
            if !float.is_finite() || super::number(float) != number {
                return Err(Error("integer changes under JCS canonicalization".into()));
            }
        }
        let float = number.parse::<f64>().map_err(|_| Self::malformed())?;
        if !float.is_finite() {
            return Err(Error("nonfinite JSON number".into()));
        }
        Ok(JsonValue::Number(float))
    }

    fn digits(&mut self, number: &mut String) -> Result<(), Error> {
        number.push(
            self.chars
                .next_if(char::is_ascii_digit)
                .ok_or_else(Self::malformed)?,
        );
        while let Some(digit) = self.chars.next_if(char::is_ascii_digit) {
            number.push(digit);
        }
        Ok(())
    }
}

impl<'de> IntoDeserializer<'de, Error> for JsonValue {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

impl<'de> de::Deserializer<'de> for JsonValue {
    type Error = Error;

    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Self::Null => visitor.visit_unit(),
            Self::Bool(value) => visitor.visit_bool(value),
            Self::Integer(value) => visitor.visit_i64(value),
            Self::Number(value) => visitor.visit_f64(value),
            Self::String(value) => visitor.visit_string(value),
            Self::Array(values) => {
                visitor.visit_seq(de::value::SeqDeserializer::new(values.into_iter()))
            }
            Self::Object(fields) => {
                visitor.visit_map(de::value::MapDeserializer::new(fields.into_iter()))
            }
        }
    }

    fn deserialize_option<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Self::Null => visitor.visit_none(),
            value => visitor.visit_some(value),
        }
    }

    fn deserialize_enum<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self {
            Self::String(value) => visitor.visit_enum(value.into_deserializer()),
            Self::Object(fields) if fields.len() == 1 => {
                visitor.visit_enum(JsonVariant(fields.into_iter().next().expect("one field")))
            }
            _ => Err(Error("expected JSON enum name".into())),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf unit
        unit_struct newtype_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

struct JsonVariant((String, JsonValue));

impl<'de> de::EnumAccess<'de> for JsonVariant {
    type Error = Error;
    type Variant = JsonValue;

    fn variant_seed<S: de::DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), Error> {
        Ok((seed.deserialize(self.0.0.into_deserializer())?, self.0.1))
    }
}

impl<'de> de::VariantAccess<'de> for JsonValue {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        Err(Error("expected a unit variant name".into()))
    }

    fn newtype_variant_seed<S: de::DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, Error> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: de::Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_seq(self, visitor)
    }

    fn struct_variant<V: de::Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_map(self, visitor)
    }
}

impl serde::Serialize for JsonValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Integer(value) => serializer.serialize_i64(*value),
            Self::Number(value) => serializer.serialize_f64(*value),
            Self::String(value) => serializer.serialize_str(value),
            Self::Array(values) => values.serialize(serializer),
            Self::Object(fields) => fields.serialize(serializer),
        }
    }
}
