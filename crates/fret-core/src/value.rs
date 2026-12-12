//! Values and path identifiers shared by bindings and input actions.

use std::{
    collections::BTreeMap,
    fmt,
    hash::{Hash, Hasher},
    mem::discriminant,
    sync::Arc,
};

use fret_render::{Color, TextureId};
use serde::{Deserialize, Serialize};
use smol_str::{SmolStr, format_smolstr};

use crate::layout::Length;

/// Typed identity encoded in a node or logical focus address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKey<'a> {
    /// A text identity, including digit strings.
    Text(&'a str),
    /// A signed integer identity.
    Signed(i64),
    /// An unsigned integer identity, distinct from a signed integer.
    Unsigned(u64),
}

impl<'a> NodeKey<'a> {
    /// Encodes the identity as a string. Integer addresses fit in inline storage.
    pub fn encode(self) -> SmolStr {
        match self {
            Self::Text(value) if value.starts_with('\0') => format_smolstr!("\0{value}"),
            Self::Text(value) => SmolStr::new(value),
            Self::Signed(value) => format_smolstr!("\0i{value}"),
            Self::Unsigned(value) => format_smolstr!("\0u{value}"),
        }
    }

    /// Decodes an address produced by [`Self::encode`].
    pub fn decode(key: &'a str) -> Option<Self> {
        let Some(encoded) = key.strip_prefix('\0') else {
            return Some(Self::Text(key));
        };
        if encoded.starts_with('\0') {
            Some(Self::Text(encoded))
        } else if let Some(signed) = encoded.strip_prefix('i') {
            signed.parse().ok().map(Self::Signed)
        } else {
            encoded.strip_prefix('u')?.parse().ok().map(Self::Unsigned)
        }
    }
}

/// Interned data path. The data store owns the interning table and the value slots.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathId(pub u32);

impl PathId {
    /// Reserved path that invalidates locale-dependent data expressions.
    pub const LOCALE_REV: Self = Self(0);
}

/// A zero-based component of a `Vec2`, `Vec3`, or `Vec4` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VectorChannel {
    /// First component, present in all supported vector widths.
    X,
    /// Second component, present in all supported vector widths.
    Y,
    /// Third component, available on three- and four-component vectors.
    Z,
    /// Fourth component, available only on four-component vectors.
    W,
}

impl VectorChannel {
    /// Returns the component's zero-based storage index.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Converts an index in `0..4` to its component, independent of vector width.
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::X),
            1 => Some(Self::Y),
            2 => Some(Self::Z),
            3 => Some(Self::W),
            _ => None,
        }
    }

    /// Accepts the lowercase component names `x`, `y`, `z`, and `w`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            "z" => Some(Self::Z),
            "w" => Some(Self::W),
            _ => None,
        }
    }

    /// Reads a finite component as `UiValue::F64`.
    pub fn project(self, vector: &UiValue) -> Option<UiValue> {
        let value = *vector.as_vector()?.get(self.index())?;
        value.is_finite().then_some(UiValue::F64(f64::from(value)))
    }

    /// Replaces one component of the supplied vector with a finite numeric scalar.
    pub fn merge(self, vector: &UiValue, scalar: &UiValue) -> Option<UiValue> {
        let value = match scalar {
            UiValue::I64(value) => *value as f32,
            UiValue::U64(value) => *value as f32,
            UiValue::F64(value) => *value as f32,
            _ => return None,
        };
        if !value.is_finite() {
            return None;
        }
        let mut updated = vector.clone();
        let components: &mut [f32] = match &mut updated {
            UiValue::Vec2(values) => values,
            UiValue::Vec3(values) => values,
            UiValue::Vec4(values) => values,
            _ => return None,
        };
        *components.get_mut(self.index())? = value;
        Some(updated)
    }
}

/// Value shared by action payloads, bindings, and the reflection bridge.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum UiValue {
    /// Explicitly absent value, also used to reset authored properties to their defaults.
    #[default]
    Null,
    /// Boolean value for flags and predicates.
    Bool(bool),
    /// Signed 64-bit integer, preserving its exact value.
    I64(i64),
    /// Double-precision scalar. Individual consumers can require a finite value.
    F64(f64),
    /// Two single-precision components in `[x, y]` order.
    Vec2([f32; 2]),
    /// Three single-precision components in `[x, y, z]` order.
    Vec3([f32; 3]),
    /// Four single-precision components in `[x, y, z, w]` order.
    Vec4([f32; 4]),
    /// Linear RGBA color as represented by the renderer.
    Color(Color),
    /// Layout dimension retaining its authored unit or intrinsic sizing rule.
    Length(Length),
    /// Shared UTF-8 text.
    Str(Arc<str>),
    /// Handle to a texture managed by the host or renderer.
    Texture(TextureId),
    /// Shared sequence in insertion order.
    List(Arc<[UiValue]>),
    /// Shared string-keyed object iterated in sorted key order.
    Object(Arc<BTreeMap<SmolStr, UiValue>>),
    /// Exact unsigned 64-bit integer. Serde carries its decimal digits under the `$u64` tag.
    #[serde(rename = "$u64")]
    U64(#[serde(with = "decimal_u64")] u64),
}

// Float identity normalizes signed zero and preserves the bit pattern of NaNs.
fn f32_key(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}
fn f64_key(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn length_key(value: Length) -> (Option<crate::layout::SafeEdge>, u32) {
    match value {
        Length::Px(v)
        | Length::Percent(v)
        | Length::Vw(v)
        | Length::Vh(v)
        | Length::Vmin(v)
        | Length::Vmax(v)
        | Length::Rem(v) => (None, f32_key(v)),
        Length::SafeInset(edge, v) => (Some(edge), f32_key(v)),
        _ => (None, 0),
    }
}

impl PartialEq for UiValue {
    fn eq(&self, other: &Self) -> bool {
        use UiValue::*;
        match (self, other) {
            (Null, Null) => true,
            (Bool(a), Bool(b)) => a == b,
            (I64(a), I64(b)) => a == b,
            (U64(a), U64(b)) => a == b,
            (F64(a), F64(b)) => f64_key(*a) == f64_key(*b),
            (Vec2(a), Vec2(b)) => a.map(f32_key) == b.map(f32_key),
            (Vec3(a), Vec3(b)) => a.map(f32_key) == b.map(f32_key),
            (Vec4(a), Vec4(b)) => a.map(f32_key) == b.map(f32_key),
            (Color(a), Color(b)) => a.to_array().map(f32_key) == b.to_array().map(f32_key),
            (Length(a), Length(b)) => match (a, b) {
                (crate::layout::Length::Calc(a), crate::layout::Length::Calc(b)) => a == b,
                _ => discriminant(a) == discriminant(b) && length_key(*a) == length_key(*b),
            },
            (Str(a), Str(b)) => a == b,
            (Texture(a), Texture(b)) => a == b,
            (List(a), List(b)) => a == b,
            (Object(a), Object(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for UiValue {}
impl Hash for UiValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        discriminant(self).hash(state);
        match self {
            Self::Null => {}
            Self::Bool(value) => value.hash(state),
            Self::I64(value) => value.hash(state),
            Self::U64(value) => value.hash(state),
            Self::F64(value) => f64_key(*value).hash(state),
            Self::Vec2(value) => value.map(f32_key).hash(state),
            Self::Vec3(value) => value.map(f32_key).hash(state),
            Self::Vec4(value) => value.map(f32_key).hash(state),
            Self::Color(value) => value.to_array().map(f32_key).hash(state),
            Self::Length(value) => {
                discriminant(value).hash(state);
                if let Length::Calc(id) = value {
                    id.hash(state);
                } else {
                    length_key(*value).hash(state);
                }
            }
            Self::Str(value) => value.hash(state),
            Self::Texture(value) => value.hash(state),
            Self::List(value) => value.hash(state),
            Self::Object(value) => value.hash(state),
        }
    }
}

impl fmt::Display for UiValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("null"),
            Self::Bool(value) => value.fmt(formatter),
            Self::I64(value) => value.fmt(formatter),
            Self::U64(value) => value.fmt(formatter),
            Self::F64(value) => value.fmt(formatter),
            Self::Str(value) => formatter.write_str(value),
            _ => fmt::Debug::fmt(self, formatter),
        }
    }
}

impl UiValue {
    /// Checks the byte limit of every string, including object keys.
    pub fn strings_fit(&self, max_bytes: usize) -> bool {
        let mut pending: smallvec::SmallVec<[_; 8]> = smallvec::smallvec![self];
        while let Some(value) = pending.pop() {
            match value {
                Self::Str(text) if text.len() > max_bytes => return false,
                Self::List(values) => pending.extend(values.iter()),
                Self::Object(fields) => {
                    if fields.keys().any(|key| key.len() > max_bytes) {
                        return false;
                    }
                    pending.extend(fields.values());
                }
                _ => {}
            }
        }
        true
    }

    /// Borrows the string without coercing other value kinds.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn pixel_scalar(&self) -> Option<f32> {
        let value = match self {
            Self::I64(value) => *value as f32,
            Self::U64(value) => *value as f32,
            Self::F64(value) => *value as f32,
            Self::Length(Length::Px(value)) => *value,
            _ => return None,
        };
        value.is_finite().then_some(value)
    }

    /// Interprets a value as an authored length. Finite numbers are logical pixels,
    /// `Null` means `auto`, and the intrinsic keywords are accepted as strings.
    pub fn length(&self) -> Option<Length> {
        match self {
            Self::Length(value) => value.is_finite().then_some(*value),
            Self::Null => Some(Length::Auto),
            Self::Str(value) => match value.as_ref() {
                "auto" => Some(Length::Auto),
                "min-content" => Some(Length::MinContent),
                "max-content" => Some(Length::MaxContent),
                _ => None,
            },
            value => value.pixel_scalar().map(Length::Px),
        }
    }
}

macro_rules! value_accessors {
    ($($(#[$doc:meta])* $get:ident : $ty:ty = $variant:ident),+ $(,)?) => {$ (
        impl UiValue {
            $(#[$doc])*
            pub fn $get(&self) -> Option<$ty> {
                match self { Self::$variant(value) => Some(*value), _ => None }
            }
        }

        impl From<$ty> for UiValue {
            fn from(value: $ty) -> Self { Self::$variant(value) }
        }
    )+};
}

value_accessors! {
    /// Reads a boolean with no numeric or string coercion.
    as_bool: bool = Bool,
    /// Reads an unsigned integer stored as `U64`.
    as_u64: u64 = U64,
    /// Reads an existing renderer color value.
    as_color: Color = Color,
    /// Copies the components of an exact two-component vector.
    as_vec2: [f32; 2] = Vec2,
    /// Copies the components of an exact three-component vector.
    as_vec3: [f32; 3] = Vec3,
    /// Copies the components of an exact four-component vector.
    as_vec4: [f32; 4] = Vec4,
    /// Reads the stored texture handle without resolving its resource.
    as_texture: TextureId = Texture,
    /// Reads a directly stored length. Use [`Self::length`] for authored length coercion.
    as_length: Length = Length,
}

impl UiValue {
    /// Converts an unsigned integer only when the result is exactly representable.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::F64(value) => Some(*value),
            Self::U64(value) => {
                let float = *value as f64;
                ((float as u128) == u128::from(*value)).then_some(float)
            }
            _ => None,
        }
    }

    /// Reads a signed integer or converts an unsigned value within the signed range.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::I64(value) => Some(*value),
            Self::U64(value) => i64::try_from(*value).ok(),
            _ => None,
        }
    }

    /// Borrows the components of a `Vec2`, `Vec3`, or `Vec4` value.
    pub fn as_vector(&self) -> Option<&[f32]> {
        match self {
            Self::Vec2(values) => Some(values),
            Self::Vec3(values) => Some(values),
            Self::Vec4(values) => Some(values),
            _ => None,
        }
    }

    /// Borrows the elements of a list in their stored order.
    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(values) => Some(values),
            _ => None,
        }
    }

    /// Borrows the fields of an object in a map ordered by field name.
    pub fn as_object(&self) -> Option<&BTreeMap<SmolStr, Self>> {
        match self {
            Self::Object(values) => Some(values),
            _ => None,
        }
    }
}

macro_rules! value_from {
    ($variant:ident: $($ty:ty),+ $(,)?) => {$ (
        impl From<$ty> for UiValue {
            fn from(value: $ty) -> Self { Self::$variant(value.into()) }
        }
    )+};
}

value_from!(I64: i32, u32, i64);
value_from!(F64: f32, f64);
value_from!(Str: &str, String, SmolStr, Arc<str>);
value_from!(List: Vec<UiValue>, Arc<[UiValue]>);
value_from!(Object: BTreeMap<SmolStr, UiValue>, Arc<BTreeMap<SmolStr, UiValue>>);

pub(crate) fn update<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

pub(crate) fn update_str(slot: &mut SmolStr, value: &Arc<str>) -> bool {
    if slot.as_str() == value.as_ref() {
        return false;
    }
    *slot = SmolStr::from(Arc::clone(value));
    true
}

mod decimal_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.is_empty()
            || (text.len() > 1 && text.starts_with('0'))
            || !text.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(D::Error::custom("expected canonical unsigned decimal"));
        }
        text.parse().map_err(D::Error::custom)
    }
}
