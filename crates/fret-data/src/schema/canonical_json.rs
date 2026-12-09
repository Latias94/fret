use std::{collections::BTreeMap, fmt::Write};

use serde::{Deserialize, Serialize, de, ser};

mod parse;
pub(super) use parse::parse_descriptor_json;
pub(crate) use parse::{JsonValue, parse_json};

/// A wire number retaining exact signed integers through schema validation.
#[derive(Clone, Copy, Debug)]
pub struct DescriptorNumber(Number);

#[derive(Clone, Copy, Debug)]
enum Number {
    Signed(i64),
    Unsigned(u64),
    Float(f64),
}

impl DescriptorNumber {
    /// Creates a descriptor number if the value is finite.
    pub fn new(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self(Number::Float(value)))
    }

    /// Returns the underlying finite number.
    pub fn get(self) -> f64 {
        match self.0 {
            Number::Signed(value) => value as f64,
            Number::Unsigned(value) => value as f64,
            Number::Float(value) => value,
        }
    }

    pub(super) fn signed(self) -> Option<i64> {
        match self.0 {
            Number::Signed(value) => Some(value),
            Number::Unsigned(value) => i64::try_from(value).ok(),
            Number::Float(_) => None,
        }
    }

    pub(super) fn is_jcs_exact(self) -> bool {
        match self.0 {
            Number::Signed(value) => number(value as f64).parse() == Ok(value),
            Number::Unsigned(value) => number(value as f64).parse() == Ok(value),
            Number::Float(_) => true,
        }
    }
}

impl PartialEq for DescriptorNumber {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (Number::Signed(a), Number::Signed(b)) => a == b,
            (Number::Unsigned(a), Number::Unsigned(b)) => a == b,
            (Number::Float(a), Number::Float(b)) => a == b,
            _ if self.is_jcs_exact() && other.is_jcs_exact() => self.get() == other.get(),
            _ => false,
        }
    }
}

impl Eq for DescriptorNumber {}

impl Serialize for DescriptorNumber {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Number::Signed(value) => serializer.serialize_i64(value),
            Number::Unsigned(value) => serializer.serialize_u64(value),
            Number::Float(value) => serializer.serialize_f64(value),
        }
    }
}

/// A data-only JSON wire value for a descriptor default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WireValue {
    /// A JSON null.
    Null,
    /// A JSON boolean.
    Bool(bool),
    /// A finite JSON number.
    Number(DescriptorNumber),
    /// A JSON string.
    String(String),
    /// An ordered JSON array.
    Array(Vec<Self>),
    /// A JSON object with unique string keys.
    Object(BTreeMap<String, Self>),
}

/// Parses the canonical decimal payload of a tagged `$u64` wire value.
pub fn canonical_u64(value: &str) -> Option<u64> {
    if value.is_empty()
        || value.len() > 1 && value.starts_with('0')
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

impl WireValue {
    pub(super) fn is_jcs_exact(&self) -> bool {
        match self {
            Self::Number(number) => number.is_jcs_exact(),
            Self::Array(values) => values.iter().all(Self::is_jcs_exact),
            Self::Object(fields) => fields.values().all(Self::is_jcs_exact),
            _ => true,
        }
    }

    pub(super) fn valid_tags(&self) -> bool {
        match self {
            Self::Array(values) => values.iter().all(Self::valid_tags),
            Self::Object(fields) if fields.contains_key("$u64") => self.unsigned().is_some(),
            Self::Object(fields) => fields.values().all(Self::valid_tags),
            _ => true,
        }
    }

    pub(super) fn unsigned(&self) -> Option<u64> {
        match self {
            Self::Object(fields) if fields.len() == 1 => match fields.get("$u64")? {
                Self::String(value) => canonical_u64(value),
                _ => None,
            },
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for WireValue {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = WireValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON wire value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<WireValue, E> {
                Ok(WireValue::Null)
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<WireValue, E> {
                Ok(WireValue::Bool(value))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<WireValue, E> {
                Ok(WireValue::Number(DescriptorNumber(Number::Signed(value))))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<WireValue, E> {
                Ok(WireValue::Number(DescriptorNumber(Number::Unsigned(value))))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<WireValue, E> {
                DescriptorNumber::new(value)
                    .map(WireValue::Number)
                    .ok_or_else(|| E::custom("nonfinite wire number"))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<WireValue, E> {
                Ok(WireValue::String(value.into()))
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<WireValue, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element()? {
                    values.push(value);
                }
                Ok(WireValue::Array(values))
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<WireValue, A::Error> {
                let mut fields = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, WireValue>()? {
                    if fields.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate wire object member"));
                    }
                }
                Ok(WireValue::Object(fields))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

pub(super) fn to_string(value: &impl Serialize) -> String {
    try_to_string(value).expect("validated descriptor JSON schema")
}

pub(super) fn try_to_string(value: &impl Serialize) -> Result<String, Error> {
    value.serialize(Json::VALUE)
}

pub(crate) fn executable_to_string(value: &impl Serialize) -> Result<String, Error> {
    value.serialize(Json {
        exact_integers: true,
        ..Json::VALUE
    })
}

pub(super) fn set_key(value: &impl Serialize) -> Result<String, Error> {
    value.serialize(Json::KEY)
}

#[derive(Clone, Copy)]
struct Json {
    raw_string: bool,
    exact_integers: bool,
}

impl Json {
    const VALUE: Self = Self {
        raw_string: false,
        exact_integers: false,
    };
    const KEY: Self = Self {
        raw_string: true,
        exact_integers: false,
    };
}

macro_rules! integer_methods {
    ($($method:ident: $kind:ty),+ $(,)?) => {
        $(fn $method(self, value: $kind) -> Result<Self::Ok, Self::Error> {
            if self.exact_integers { return Ok(value.to_string()); }
            let canonical = number(value as f64);
            if canonical.parse() != Ok(value) {
                return Err(Error("integer changes under JCS canonicalization".into()));
            }
            Ok(canonical)
        })+
    };
}

impl serde::Serializer for Json {
    type Ok = String;
    type Error = Error;
    type SerializeSeq = Array;
    type SerializeTuple = Array;
    type SerializeTupleStruct = ser::Impossible<String, Error>;
    type SerializeTupleVariant = TupleVariant;
    type SerializeMap = Object;
    type SerializeStruct = Object;
    type SerializeStructVariant = StructVariant;

    integer_methods!(serialize_i8: i8, serialize_i16: i16, serialize_i32: i32, serialize_i64: i64,
        serialize_u8: u8, serialize_u16: u16, serialize_u32: u32, serialize_u64: u64);

    fn serialize_f32(self, value: f32) -> Result<String, Error> {
        self.serialize_f64(f64::from(value))
    }

    fn serialize_f64(self, value: f64) -> Result<String, Error> {
        if !value.is_finite() {
            return Err(Error("nonfinite wire number".into()));
        }
        Ok(number(value))
    }

    fn serialize_bool(self, value: bool) -> Result<String, Error> {
        Ok(value.to_string())
    }

    fn serialize_char(self, value: char) -> Result<String, Error> {
        self.serialize_str(value.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, value: &str) -> Result<String, Error> {
        if self.raw_string {
            return Ok(value.into());
        }
        let mut output = String::new();
        quote(value, &mut output);
        Ok(output)
    }

    fn serialize_unit(self) -> Result<String, Error> {
        Ok("null".into())
    }

    fn serialize_none(self) -> Result<String, Error> {
        self.serialize_unit()
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<String, Error> {
        value.serialize(self)
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<String, Error> {
        self.serialize_str(variant)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<String, Error> {
        value.serialize(self)
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Array, Error> {
        Ok(Array("[".into(), self))
    }

    fn serialize_struct(self, _: &'static str, len: usize) -> Result<Object, Error> {
        self.serialize_map(Some(len))
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Object, Error> {
        Ok(Object {
            fields: Vec::with_capacity(len.unwrap_or_default()),
            key: None,
            serializer: self,
        })
    }

    fn serialize_bytes(self, _: &[u8]) -> Result<String, Error> {
        Err(Error::unsupported())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<String, Error> {
        Err(Error::unsupported())
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<String, Error> {
        if !self.exact_integers {
            return Err(Error::unsupported());
        }
        Ok(variant_object(variant, value.serialize(self)?))
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Error> {
        if !self.exact_integers {
            return Err(Error::unsupported());
        }
        self.serialize_seq(None)
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        Err(Error::unsupported())
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        if !self.exact_integers {
            return Err(Error::unsupported());
        }
        Ok(TupleVariant(variant, self.serialize_seq(Some(len))?))
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        if !self.exact_integers {
            return Err(Error::unsupported());
        }
        Ok(StructVariant(variant, self.serialize_map(Some(len))?))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Error(String);

impl Error {
    fn unsupported() -> Self {
        Self("unsupported descriptor JSON type".into())
    }
}

impl ser::Error for Error {
    fn custom<T: std::fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: std::fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

fn variant_object(variant: &str, value: String) -> String {
    let mut output = String::from("{");
    quote(variant, &mut output);
    output.push(':');
    output.push_str(&value);
    output.push('}');
    output
}

struct Array(String, Json);

impl ser::SerializeSeq for Array {
    type Ok = String;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        self.0.push_str(&value.serialize(self.1)?);
        Ok(())
    }

    fn end(mut self) -> Result<String, Error> {
        self.0.push(']');
        Ok(self.0)
    }
}

impl ser::SerializeTuple for Array {
    type Ok = String;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<String, Error> {
        ser::SerializeSeq::end(self)
    }
}

struct TupleVariant(&'static str, Array);

impl ser::SerializeTupleVariant for TupleVariant {
    type Ok = String;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeSeq::serialize_element(&mut self.1, value)
    }

    fn end(self) -> Result<String, Error> {
        Ok(variant_object(self.0, ser::SerializeSeq::end(self.1)?))
    }
}

struct Object {
    fields: Vec<(String, String)>,
    key: Option<String>,
    serializer: Json,
}

impl ser::SerializeMap for Object {
    type Ok = String;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Error> {
        self.key = Some(key.serialize(Json::KEY)?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let key = self.key.take().ok_or_else(Error::unsupported)?;
        self.fields.push((key, value.serialize(self.serializer)?));
        Ok(())
    }

    fn end(mut self) -> Result<String, Error> {
        self.fields
            .sort_unstable_by(|(left, _), (right, _)| compare_keys(left, right));
        let mut output = String::from("{");
        for (key, value) in self.fields {
            if output.len() > 1 {
                output.push(',');
            }
            quote(&key, &mut output);
            output.push(':');
            output.push_str(&value);
        }
        output.push('}');
        Ok(output)
    }
}

impl ser::SerializeStruct for Object {
    type Ok = String;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.fields
            .push((key.into(), value.serialize(self.serializer)?));
        Ok(())
    }

    fn end(self) -> Result<String, Error> {
        ser::SerializeMap::end(self)
    }
}

struct StructVariant(&'static str, Object);

impl ser::SerializeStructVariant for StructVariant {
    type Ok = String;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(&mut self.1, key, value)
    }

    fn end(self) -> Result<String, Error> {
        Ok(variant_object(self.0, ser::SerializeStruct::end(self.1)?))
    }
}

/// Compares JSON object keys by UTF-16 code units, as specified by RFC 8785.
pub fn compare_keys(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// Appends a quoted JSON string using the escaping rules of RFC 8785.
pub fn quote(value: &str, output: &mut String) {
    output.push('"');
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{0008}' => output.push_str("\\b"),
            '\t' => output.push_str("\\t"),
            '\n' => output.push_str("\\n"),
            '\u{000c}' => output.push_str("\\f"),
            '\r' => output.push_str("\\r"),
            '\u{0000}'..='\u{001f}' => write!(output, "\\u{:04x}", ch as u32).unwrap(),
            _ => output.push(ch),
        }
    }
    output.push('"');
}

fn number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    let absolute = value.abs();
    let shortest = format!("{absolute:e}");
    let (significand, _) = shortest.split_once('e').unwrap();
    let precision = significand.bytes().filter(u8::is_ascii_digit).count() - 1;
    let rounded = format!("{absolute:.precision$e}");
    let canonical = if rounded.parse::<f64>() == Ok(absolute) {
        &rounded
    } else {
        &shortest
    };
    let (significand, exponent) = canonical.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let digits = significand.replace('.', "");
    let digits = digits.trim_end_matches('0');
    let mut output = String::new();
    if value.is_sign_negative() {
        output.push('-');
    }
    if !(-6..21).contains(&exponent) {
        output.push_str(&digits[..1]);
        if digits.len() > 1 {
            output.push('.');
            output.push_str(&digits[1..]);
        }
        write!(output, "e{exponent:+}").unwrap();
    } else if exponent < 0 {
        output.push_str("0.");
        output.extend(std::iter::repeat_n('0', (-1 - exponent) as usize));
        output.push_str(digits);
    } else {
        let point = (exponent + 1) as usize;
        if digits.len() <= point {
            output.push_str(digits);
            output.extend(std::iter::repeat_n('0', point - digits.len()));
        } else {
            output.push_str(&digits[..point]);
            output.push('.');
            output.push_str(&digits[point..]);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn rfc_8785_number_vectors() {
        for (bits, expected) in [
            (0x8000_0000_0000_0000, "0"),
            (0x0000_0000_0000_0001, "5e-324"),
            (0x7fef_ffff_ffff_ffff, "1.7976931348623157e+308"),
            (0x4340_0000_0000_0000, "9007199254740992"),
            (0x4430_0000_0000_0000, "295147905179352830000"),
            (0x44b5_2d02_c7e1_4af5, "9.999999999999997e+22"),
            (0x44b5_2d02_c7e1_4af6, "1e+23"),
            (0x44b5_2d02_c7e1_4af7, "1.0000000000000001e+23"),
            (0x444b_1ae4_d6e2_ef4e, "999999999999999700000"),
            (0x444b_1ae4_d6e2_ef4f, "999999999999999900000"),
            (0x444b_1ae4_d6e2_ef50, "1e+21"),
            (0x3eb0_c6f7_a0b5_ed8c, "9.999999999999997e-7"),
            (0x3eb0_c6f7_a0b5_ed8d, "0.000001"),
            (0x4314_3ff3_c1cb_0959, "1424953923781206.2"),
        ] {
            assert_eq!(number(f64::from_bits(bits)), expected, "{bits:x}");
        }
    }
}
