//! Interned paths, typed handles, and value keys for reactive bindings.

use crate::macros::{accessors, data_records};
use fret_core::layout::Length;
pub use fret_core::value::{PathId, UiValue};
use fret_render::{Color, TextureId};
use rustc_hash::FxHashMap;
use smol_str::{SmolStr, format_smolstr};
use std::{
    hash::{Hash, Hasher},
    marker::PhantomData,
    sync::Arc,
};
use thiserror::Error;
const LOCALE_REV_NAME: &str = "$locale.rev";
pub(crate) const INPUT_DEVICE_PATH: &str = "ui.input.device";
pub(crate) const REDUCED_MOTION_PATH: &str = "$env.reduced-motion";
accessors! {
    pub(crate) fn value_at(values: &[UiValue], path: PathId) -> &UiValue =
        values.get(path.0 as usize).unwrap_or(&UiValue::Null);
    pub(crate) fn is_system_token(path: &str) -> bool =
        path == INPUT_DEVICE_PATH || path.starts_with("$env.") || path.starts_with("$locale.");
    pub(crate) fn token_path(path: &str) -> bool = path.starts_with('$') || path == INPUT_DEVICE_PATH;
}

data_records! {
    /// Interns data paths in dense slots, beginning with the locale revision.
    [Clone, Default] pub struct PathInterner { ids: FxHashMap<SmolStr, PathId>, names: Vec<SmolStr> }
    /// Ownership of a path in the shared value store.
    [Clone, Copy, PartialEq, Eq, Hash, Default] pub enum PathOrigin { #[default] Host, Local, Token }
    /// Visibility in declarative expressions and data inspection.
    [Clone, Copy, PartialEq, Eq, Default] pub enum PathPrivacy { #[default] Public, Secret }
    /// A value with stable equality and hashing for selectors and keyed rows.
    [Clone, PartialEq, Eq, Hash] pub enum ValueKey { Null, Bool(bool), I64(i64), Str(Arc<str>), Texture(TextureId) }
}
impl PathInterner {
    pub fn intern(&mut self, path: &str) -> PathId {
        self.id(path).unwrap_or_else(|| {
            let id = PathId((self.names.len() + 1) as u32);
            let name = SmolStr::new(path);
            self.ids.insert(name.clone(), id);
            self.names.push(name);
            id
        })
    }
    accessors! {
        pub(crate) fn truncate(&mut self, count: usize) -> () = {
            for name in self.names.drain(count..) { self.ids.remove(&name); }
        };
        pub fn id(&self, path: &str) -> Option<PathId> =
            if path == LOCALE_REV_NAME { Some(PathId::LOCALE_REV) } else { self.ids.get(path).copied() };
        pub fn resolve(&self, id: PathId) -> Option<&str> = match id {
            PathId::LOCALE_REV => Some(LOCALE_REV_NAME),
            PathId(index) => self.names.get(index as usize - 1).map(SmolStr::as_str),
        };
    }
}
/// Namespace prefix for local paths in a mount, such as `mod.inventory`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountId(pub SmolStr);
impl MountId {
    accessors! {
        pub fn qualify(&self, path: &str) -> SmolStr = format_smolstr!("{}.{path}", self.0);
        pub(crate) fn contains(&self, path: &str) -> bool =
            path.strip_prefix(self.0.as_str()).is_some_and(|suffix| suffix.starts_with('.'));
    }
}

/// A typed path handle with the same representation as [`PathId`].
#[derive(Debug)]
#[repr(transparent)]
pub struct PathKey<T>(PathId, PhantomData<fn() -> T>);
impl<T> Copy for PathKey<T> {}
impl<T> Clone for PathKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> PartialEq for PathKey<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T> Eq for PathKey<T> {}
impl<T> Hash for PathKey<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}
impl<T> PathKey<T> {
    pub(crate) const fn new(id: PathId) -> Self {
        Self(id, PhantomData)
    }
    pub const fn id(self) -> PathId {
        self.0
    }
}

macro_rules! value_kinds {
    ($($kind:ident => $($name:literal)|+),+ $(,)?) => {
        /// The storage representation shared by codecs for the same value variant.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ValueKind { $($kind),+ }
        impl From<&UiValue> for ValueKind {
            fn from(value: &UiValue) -> Self {
                match value { $(UiValue::$kind { .. } => Self::$kind),+ }
            }
        }
        impl ValueKind {
            pub(crate) fn named(name: &str) -> Option<Self> {
                match name {
                    $($($name)|+ => Some(Self::$kind),)+
                    _ => None,
                }
            }
        }
    };
}
value_kinds!(
    Null => "null", Bool => "bool", I64 => "int" | "i32" | "i64", F64 => "float" | "f32" | "f64",
    Vec2 => "vec2", Vec3 => "vec3", Vec4 => "vec4", Color => "color", Length => "length",
    Str => "string" | "str", Texture => "texture", List => "list", Object => "object",
);
mod private {
    pub trait Sealed {}
}

/// Converts a supported Rust type to and from its canonical value variant.
pub trait UiValueCodec: private::Sealed + Sized {
    const KIND: ValueKind;
    /// Returns `None` if the value cannot be represented by the storage kind.
    fn encode(self) -> Option<UiValue>;
    fn decode(value: &UiValue) -> Option<Self>;
}
macro_rules! codec {
    ($ty:ty, $variant:ident, $owned:ident => $encode:expr, $inner:ident => $decode:expr) => {
        impl private::Sealed for $ty {}
        impl UiValueCodec for $ty {
            const KIND: ValueKind = ValueKind::$variant;
            fn encode(self) -> Option<UiValue> {
                let $owned = self;
                Some(UiValue::$variant($encode))
            }
            fn decode(value: &UiValue) -> Option<Self> {
                match value {
                    UiValue::$variant($inner) => $decode,
                    _ => None,
                }
            }
        }
    };
    ($($ty:ty => $variant:ident),+ $(,)?) => {
        $(codec!($ty, $variant, value => value, value => Some(*value));)+
    };
}
codec!(bool => Bool, i64 => I64, f64 => F64, [f32; 2] => Vec2, [f32; 3] => Vec3, [f32; 4] => Vec4);
codec!(Color => Color, Length => Length, TextureId => Texture);
codec!(i32, I64, value => i64::from(value), value => i32::try_from(*value).ok());
codec!(f32, F64, value => f64::from(value), value => {
    let narrowed = *value as f32;
    (!value.is_finite() || narrowed.is_finite()).then_some(narrowed)
});
codec!(Arc<str>, Str, value => value, value => Some(Arc::clone(value)));
codec!(SmolStr, Str, value => Arc::from(value), value => Some(SmolStr::from(Arc::clone(value))));
codec!(String, Str, value => Arc::from(value), value => Some(value.to_string()));
codec!(u32, I64, value => i64::from(value), value => u32::try_from(*value).ok());

macro_rules! unsigned_codecs {
    ($($ty:ty),+) => {$ (
        impl private::Sealed for $ty {}
        impl UiValueCodec for $ty {
            const KIND: ValueKind = ValueKind::I64;
            fn encode(self) -> Option<UiValue> { i64::try_from(self).ok().map(UiValue::I64) }
            fn decode(value: &UiValue) -> Option<Self> { Self::try_from(value.as_i64()?).ok() }
        }
    )+};
}

unsigned_codecs!(u64, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{0:?} cannot be used as a selector or row key")]
pub struct ValueKeyError(pub ValueKind);
impl TryFrom<&UiValue> for ValueKey {
    type Error = ValueKeyError;
    fn try_from(value: &UiValue) -> Result<Self, Self::Error> {
        const I64_RANGE: std::ops::Range<f64> = i64::MIN as f64..-(i64::MIN as f64);
        Ok(match value {
            UiValue::Null => Self::Null,
            UiValue::Bool(value) => Self::Bool(*value),
            UiValue::I64(value) => Self::I64(*value),
            UiValue::F64(value) if value.fract() == 0.0 && I64_RANGE.contains(value) => {
                Self::I64(*value as i64)
            }
            UiValue::Str(value) => Self::Str(Arc::clone(value)),
            UiValue::Texture(value) => Self::Texture(*value),
            _ => return Err(ValueKeyError(value.into())),
        })
    }
}
