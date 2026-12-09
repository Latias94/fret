//! Positional encoding of the IR schema's Serde fields and enum indices.
//! Use a new schema version if field or variant order changes.
//! Integers use unsigned LEB128 with zigzag encoding for signed values. Floats
//! use finite IEEE bits in little-endian order. Variable collections carry an
//! item count, and maps use ordered UTF-8 keys. Each collection item consumes
//! at least one byte in this schema.

use serde::{Deserialize, Serialize, de, ser};

use super::{FretbError, MAX_PAYLOAD};

const MAX_DEPTH: usize = 128;
const MAX_ITEMS: usize = MAX_PAYLOAD / 8;

#[derive(Debug, thiserror::Error)]
#[error("invalid FRETB2 record")]
pub(super) struct Error;

impl ser::Error for Error {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self
    }
}

impl de::Error for Error {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self
    }
}

impl From<Error> for FretbError {
    fn from(_: Error) -> Self {
        Self::Container
    }
}

type Result<T> = std::result::Result<T, Error>;

pub(super) struct Budget(usize);

impl Default for Budget {
    fn default() -> Self {
        Self(MAX_ITEMS)
    }
}

impl Budget {
    fn spend(&mut self, count: usize) -> Result<()> {
        self.0 = self.0.checked_sub(count).ok_or(Error)?;
        Ok(())
    }
}

pub(super) struct Input<'de>(&'de [u8]);

impl<'de> Input<'de> {
    pub(super) fn new(bytes: &'de [u8]) -> Self {
        Self(bytes)
    }

    pub(super) fn remaining(&self) -> &'de [u8] {
        self.0
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'de [u8]> {
        let (prefix, remaining) = self.0.split_at_checked(len).ok_or(Error)?;
        self.0 = remaining;
        Ok(prefix)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Error)
    }

    pub(super) fn word(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }

    pub(super) fn section(&mut self) -> Result<&'de [u8]> {
        let len = self.word()? as usize;
        self.take(len)
    }

    fn uint(&mut self) -> Result<u64> {
        let mut value = 0;
        for shift in (0..=63).step_by(7) {
            let [byte] = self.fixed()?;
            if shift == 63 && byte > 1 {
                return Err(Error);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return if shift == 0 || byte != 0 {
                    Ok(value)
                } else {
                    Err(Error)
                };
            }
        }
        Err(Error)
    }

    fn len(&mut self) -> Result<usize> {
        let len = usize::try_from(self.uint()?).map_err(|_| Error)?;
        if len > self.0.len() {
            return Err(Error);
        }
        Ok(len)
    }

    pub(super) fn text(&mut self) -> Result<&'de str> {
        let len = self.len()?;
        std::str::from_utf8(self.take(len)?).map_err(|_| Error)
    }
}

fn write_uint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(super) fn write_text(out: &mut Vec<u8>, text: &str) {
    write_uint(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    encode_into(&mut bytes, value, &mut Budget::default())?;
    Ok(bytes)
}

pub(super) fn encode_into(
    bytes: &mut Vec<u8>,
    value: &impl Serialize,
    budget: &mut Budget,
) -> Result<()> {
    value.serialize(Encoder {
        bytes,
        budget,
        depth: 0,
    })?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(Error);
    }
    Ok(())
}

pub(super) fn decode<'de, T: Deserialize<'de>>(bytes: &'de [u8], budget: &mut Budget) -> Result<T> {
    let mut input = Input::new(bytes);
    let value = T::deserialize(Decoder {
        input: &mut input,
        budget,
        depth: 0,
    })?;
    if !input.remaining().is_empty() {
        return Err(Error);
    }
    Ok(value)
}

struct Encoder<'a> {
    bytes: &'a mut Vec<u8>,
    budget: &'a mut Budget,
    depth: usize,
}

impl Encoder<'_> {
    fn value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        if self.depth == MAX_DEPTH {
            return Err(Error);
        }
        value.serialize(Encoder {
            bytes: self.bytes,
            budget: self.budget,
            depth: self.depth + 1,
        })
    }
}

macro_rules! encode_ints {
    ($($method:ident($kind:ty) => $wide:ident),+ $(,)?) => {
        $(fn $method(self, value: $kind) -> Result<()> {
            self.$wide(value.into())
        })+
    };
}

impl ser::Serializer for Encoder<'_> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    encode_ints! {
        serialize_u8(u8) => serialize_u64,
        serialize_u16(u16) => serialize_u64,
        serialize_u32(u32) => serialize_u64,
        serialize_i8(i8) => serialize_i64,
        serialize_i16(i16) => serialize_i64,
        serialize_i32(i32) => serialize_i64,
    }

    fn serialize_u64(self, value: u64) -> Result<()> {
        write_uint(self.bytes, value);
        Ok(())
    }

    fn serialize_i64(self, value: i64) -> Result<()> {
        self.serialize_u64(((value << 1) ^ (value >> 63)) as u64)
    }

    fn serialize_f32(self, value: f32) -> Result<()> {
        if !value.is_finite() {
            return Err(Error);
        }
        self.bytes.extend(value.to_le_bytes());
        Ok(())
    }

    fn serialize_f64(self, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err(Error);
        }
        self.bytes.extend(value.to_le_bytes());
        Ok(())
    }

    fn serialize_bool(self, value: bool) -> Result<()> {
        self.bytes.push(u8::from(value));
        Ok(())
    }

    fn serialize_char(self, value: char) -> Result<()> {
        self.serialize_str(value.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, value: &str) -> Result<()> {
        self.serialize_bytes(value.as_bytes())
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<()> {
        if value.len() > MAX_PAYLOAD.saturating_sub(self.bytes.len()) {
            return Err(Error);
        }
        write_uint(self.bytes, value.len() as u64);
        self.bytes.extend_from_slice(value);
        Ok(())
    }

    fn serialize_none(self) -> Result<()> {
        self.serialize_bool(false)
    }

    fn serialize_some<T: Serialize + ?Sized>(mut self, value: &T) -> Result<()> {
        self.bytes.push(1);
        self.value(value)
    }

    fn serialize_unit(self) -> Result<()> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<()> {
        self.serialize_unit()
    }

    fn serialize_unit_variant(self, _: &'static str, index: u32, _: &'static str) -> Result<()> {
        self.serialize_u32(index)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        mut self,
        _: &'static str,
        value: &T,
    ) -> Result<()> {
        self.value(value)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        mut self,
        _: &'static str,
        index: u32,
        _: &'static str,
        value: &T,
    ) -> Result<()> {
        write_uint(self.bytes, index.into());
        self.value(value)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self> {
        let len = len.ok_or(Error)?;
        self.budget.spend(len)?;
        write_uint(self.bytes, len as u64);
        Ok(self)
    }

    fn serialize_tuple(self, _: usize) -> Result<Self> {
        Ok(self)
    }

    fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<Self> {
        self.serialize_tuple(len)
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        index: u32,
        _: &'static str,
        len: usize,
    ) -> Result<Self> {
        write_uint(self.bytes, index.into());
        self.serialize_tuple(len)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self> {
        self.serialize_seq(len)
    }

    fn serialize_struct(self, _: &'static str, len: usize) -> Result<Self> {
        self.serialize_tuple(len)
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self> {
        self.serialize_tuple_variant(name, index, variant, len)
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

macro_rules! fields {
    ($($trait:ident::$method:ident $([$name:ty])?),+ $(,)?) => {
        $(impl ser::$trait for Encoder<'_> {
            type Ok = ();
            type Error = Error;

            fn $method<T: Serialize + ?Sized>(&mut self, $(_: $name,)? value: &T) -> Result<()> {
                self.value(value)
            }

            fn end(self) -> Result<()> {
                Ok(())
            }
        })+
    };
}

fields! {
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field,
    SerializeTupleVariant::serialize_field,
    SerializeStruct::serialize_field[&'static str],
    SerializeStructVariant::serialize_field[&'static str],
}

impl ser::SerializeMap for Encoder<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        self.value(key)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.value(value)
    }

    fn end(self) -> Result<()> {
        Ok(())
    }
}

struct Decoder<'a, 'de> {
    input: &'a mut Input<'de>,
    budget: &'a mut Budget,
    depth: usize,
}

impl<'de> Decoder<'_, 'de> {
    fn child(&mut self) -> Result<Decoder<'_, 'de>> {
        if self.depth == MAX_DEPTH {
            return Err(Error);
        }
        Ok(Decoder {
            input: self.input,
            budget: self.budget,
            depth: self.depth + 1,
        })
    }

    fn count(&mut self) -> Result<usize> {
        let len = self.input.len()?;
        self.budget.spend(len)?;
        Ok(len)
    }
}

macro_rules! decode_ints {
    ($($method:ident => $wide:ident),+ $(,)?) => {
        $(fn $method<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
            self.$wide(visitor)
        })+
    };
}

impl<'de> de::Deserializer<'de> for Decoder<'_, 'de> {
    type Error = Error;

    decode_ints! {
        deserialize_u8 => deserialize_u64,
        deserialize_u16 => deserialize_u64,
        deserialize_u32 => deserialize_u64,
        deserialize_i8 => deserialize_i64,
        deserialize_i16 => deserialize_i64,
        deserialize_i32 => deserialize_i64,
    }

    fn deserialize_any<V: de::Visitor<'de>>(self, _: V) -> Result<V::Value> {
        Err(Error)
    }

    serde::forward_to_deserialize_any! { identifier ignored_any }

    fn deserialize_u64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_u64(self.input.uint()?)
    }

    fn deserialize_i64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let value = self.input.uint()?;
        visitor.visit_i64((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    fn deserialize_f32<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let value = f32::from_le_bytes(self.input.fixed()?);
        if !value.is_finite() {
            return Err(Error);
        }
        visitor.visit_f32(value)
    }

    fn deserialize_f64<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let value = f64::from_le_bytes(self.input.fixed()?);
        if !value.is_finite() {
            return Err(Error);
        }
        visitor.visit_f64(value)
    }

    fn deserialize_bool<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.input.fixed()? {
            [0] => visitor.visit_bool(false),
            [1] => visitor.visit_bool(true),
            _ => Err(Error),
        }
    }

    fn deserialize_char<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let mut chars = self.input.text()?.chars();
        match (chars.next(), chars.next()) {
            (Some(value), None) => visitor.visit_char(value),
            _ => Err(Error),
        }
    }

    fn deserialize_str<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_borrowed_str(self.input.text()?)
    }

    fn deserialize_string<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        let len = self.input.len()?;
        visitor.visit_borrowed_bytes(self.input.take(len)?)
    }

    fn deserialize_byte_buf<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
        match self.input.fixed()? {
            [0] => visitor.visit_none(),
            [1] => visitor.visit_some(self.child()?),
            _ => Err(Error),
        }
    }

    fn deserialize_unit<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: de::Visitor<'de>>(
        mut self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        visitor.visit_newtype_struct(self.child()?)
    }

    fn deserialize_seq<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
        let len = self.count()?;
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_tuple<V: de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
        let mut fields = Fields {
            decoder: self,
            left: len,
            previous_key: None,
        };
        let value = visitor.visit_seq(&mut fields)?;
        if fields.left != 0 {
            return Err(Error);
        }
        Ok(value)
    }

    fn deserialize_tuple_struct<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: de::Visitor<'de>>(mut self, visitor: V) -> Result<V::Value> {
        let len = self.count()?;
        let mut fields = Fields {
            decoder: self,
            left: len,
            previous_key: None,
        };
        let value = visitor.visit_map(&mut fields)?;
        if fields.left != 0 {
            return Err(Error);
        }
        Ok(value)
    }

    fn deserialize_struct<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_tuple(fields.len(), visitor)
    }

    fn deserialize_enum<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        let index = u32::try_from(self.input.uint()?).map_err(|_| Error)?;
        if index as usize >= variants.len() {
            return Err(Error);
        }
        visitor.visit_enum(Variant {
            decoder: self,
            index,
        })
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

struct Fields<'a, 'de> {
    decoder: Decoder<'a, 'de>,
    left: usize,
    previous_key: Option<&'de str>,
}

impl<'de> de::SeqAccess<'de> for Fields<'_, 'de> {
    type Error = Error;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        seed.deserialize(self.decoder.child()?).map(Some)
    }
}

impl<'de> de::MapAccess<'de> for Fields<'_, 'de> {
    type Error = Error;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        let key = self.decoder.input.text()?;
        if self.previous_key.is_some_and(|previous| previous >= key) {
            return Err(Error);
        }
        self.previous_key = Some(key);
        seed.deserialize(de::value::BorrowedStrDeserializer::new(key))
            .map(Some)
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        seed.deserialize(self.decoder.child()?)
    }
}

struct Variant<'a, 'de> {
    decoder: Decoder<'a, 'de>,
    index: u32,
}

impl<'a, 'de> de::EnumAccess<'de> for Variant<'a, 'de> {
    type Error = Error;
    type Variant = Decoder<'a, 'de>;

    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant)> {
        let index = seed.deserialize(de::value::U32Deserializer::new(self.index))?;
        Ok((index, self.decoder))
    }
}

impl<'de> de::VariantAccess<'de> for Decoder<'_, 'de> {
    type Error = Error;

    fn unit_variant(self) -> Result<()> {
        Ok(())
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(mut self, seed: T) -> Result<T::Value> {
        seed.deserialize(self.child()?)
    }

    fn tuple_variant<V: de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value> {
        de::Deserializer::deserialize_tuple(self, len, visitor)
    }

    fn struct_variant<V: de::Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.tuple_variant(fields.len(), visitor)
    }
}
