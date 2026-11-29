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
            Self::Length(value) => Some(*value),
            Self::Null => Some(Length::Auto),
            Self::Str(value) if value.as_ref() == "auto" => Some(Length::Auto),
            value => value.pixel_scalar().map(Length::Px),
        }
    }
}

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
