//! Values and path identifiers shared by bindings and input actions.

use std::{collections::BTreeMap, sync::Arc};

use fret_render::{Color, TextureId};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

use crate::layout::Length;

/// Interned data path. The data store owns the interning table and the value slots.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathId(pub u32);

impl PathId {
    pub const LOCALE_REV: Self = Self(0);
}

/// A zero-based component of a `Vec2`, `Vec3`, or `Vec4` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VectorChannel {
    X,
    Y,
    Z,
    W,
}

impl VectorChannel {
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::X),
            1 => Some(Self::Y),
            2 => Some(Self::Z),
            3 => Some(Self::W),
            _ => None,
        }
    }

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
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum UiValue {
    #[default]
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    Color(Color),
    Length(Length),
    Str(Arc<str>),
    Texture(TextureId),
    List(Arc<[UiValue]>),
    Object(Arc<BTreeMap<SmolStr, UiValue>>),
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

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn pixel_scalar(&self) -> Option<f32> {
        let value = match self {
            Self::I64(value) => *value as f32,
            Self::F64(value) => *value as f32,
            Self::Length(Length::Px(value)) => *value,
            _ => return None,
        };
        value.is_finite().then_some(value)
    }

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
    ($($get:ident : $ty:ty = $variant:ident),+ $(,)?) => {$ (
        impl UiValue {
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
    as_bool: bool = Bool, as_i64: i64 = I64, as_f64: f64 = F64, as_color: Color = Color,
    as_vec2: [f32; 2] = Vec2, as_vec3: [f32; 3] = Vec3, as_vec4: [f32; 4] = Vec4,
    as_texture: TextureId = Texture, as_length: Length = Length,
}

impl UiValue {
    /// Borrows the components of a `Vec2`, `Vec3`, or `Vec4` value.
    pub fn as_vector(&self) -> Option<&[f32]> {
        match self {
            Self::Vec2(values) => Some(values),
            Self::Vec3(values) => Some(values),
            Self::Vec4(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(values) => Some(values),
            _ => None,
        }
    }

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

value_from!(I64: i32, u32);
value_from!(F64: f32);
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
