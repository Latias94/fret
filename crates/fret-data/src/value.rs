//! Interned paths, typed handles, and value keys for reactive bindings.

use crate::macros::{accessors, data_records};
use crate::store::{PathState, ValueColumns};
use fret_core::layout::Length;
pub use fret_core::value::{PathId, UiValue};
use fret_render::{Color, TextureId};
use rustc_hash::FxHashMap;
use smol_str::{SmolStr, format_smolstr};
#[cfg(feature = "source")]
use std::borrow::Cow;
use std::{
    hash::{Hash, Hasher},
    marker::PhantomData,
    mem::discriminant,
    sync::Arc,
};
use thiserror::Error;
const LOCALE_REV_NAME: &str = "$locale.rev";
const TEMPORARY_PATH: u32 = 1 << 31;
pub(crate) const INPUT_DEVICE_PATH: &str = "ui.input.device";
pub(crate) const REDUCED_MOTION_PATH: &str = "$env.reduced-motion";

/// Removes separators between ASCII digits, leaving numeric syntax and units to the caller.
#[cfg(feature = "source")]
pub(crate) fn normalize_numeric(text: &str) -> Option<Cow<'_, str>> {
    let bytes = text.as_bytes();
    if !bytes.contains(&b'_') {
        return Some(Cow::Borrowed(text));
    }
    if bytes.first() == Some(&b'_')
        || bytes.last() == Some(&b'_')
        || bytes.windows(3).any(|window| {
            window[1] == b'_' && !(window[0].is_ascii_digit() && window[2].is_ascii_digit())
        })
    {
        return None;
    }
    Some(Cow::Owned(text.replace('_', "")))
}

accessors! {
    pub(crate) fn value_at(values: ValueSlots<'_>, path: PathId) -> &UiValue =
        values.get(path).unwrap_or(&UiValue::Null);
    pub(crate) fn is_system_token(path: &str) -> bool =
        path == INPUT_DEVICE_PATH || path.starts_with("$input.") || path.starts_with("$env.") || path.starts_with("$locale.");
    pub(crate) fn token_path(path: &str) -> bool = path.starts_with('$') || path == INPUT_DEVICE_PATH;
    pub(crate) fn is_asset_path(path: &str) -> bool = path.starts_with("$asset::");
}

#[derive(Clone, Copy)]
pub(crate) struct ValueSlots<'a> {
    values: SlotValues<'a>,
    staged: Option<&'a FxHashMap<PathId, UiValue>>,
}

#[derive(Clone, Copy)]
enum SlotValues<'a> {
    Dense(&'a [UiValue]),
    Interned(&'a PathInterner, &'a ValueColumns, &'a [PathState]),
}

impl<'a> ValueSlots<'a> {
    pub(crate) fn dense(values: &'a [UiValue]) -> Self {
        Self {
            values: SlotValues::Dense(values),
            staged: None,
        }
    }

    pub(crate) fn interned(
        interner: &'a PathInterner,
        values: &'a ValueColumns,
        slots: &'a [PathState],
    ) -> Self {
        Self {
            values: SlotValues::Interned(interner, values, slots),
            staged: None,
        }
    }

    pub(crate) fn get(self, path: PathId) -> Option<&'a UiValue> {
        if let Some(value) = self.staged.and_then(|staged| staged.get(&path)) {
            return Some(value);
        }
        match self.values {
            SlotValues::Dense(values) => values.get(path.0 as usize),
            SlotValues::Interned(interner, values, _) => values.get(interner.index(path)?),
        }
    }

    pub(crate) fn contains(self, path: PathId) -> bool {
        self.staged.is_some_and(|staged| staged.contains_key(&path))
            || match self.values {
                SlotValues::Dense(values) => (path.0 as usize) < values.len(),
                SlotValues::Interned(interner, _, _) => interner.index(path).is_some(),
            }
    }

    pub(crate) fn with_staged(mut self, staged: &'a FxHashMap<PathId, UiValue>) -> Self {
        self.staged = Some(staged);
        self
    }

    pub(crate) fn read(self, path: PathId) -> Result<&'a UiValue, crate::expr::EvalError> {
        if let Some(value) = self.staged.and_then(|staged| staged.get(&path)) {
            return Ok(value);
        }
        Ok(match self.values {
            SlotValues::Dense(values) => values.get(path.0 as usize).unwrap_or(&UiValue::Null),
            SlotValues::Interned(interner, values, paths) => {
                let Some(index) = interner.index(path) else {
                    return Ok(&UiValue::Null);
                };
                paths[index].check_read_fault()?;
                &values[index]
            }
        })
    }

    pub(crate) fn read_owned(self, path: PathId) -> Result<UiValue, crate::expr::EvalError> {
        if let Some(value) = self.staged.and_then(|staged| staged.get(&path)) {
            return Ok(value.clone());
        }
        Ok(match self.values {
            SlotValues::Dense(values) => values.get(path.0 as usize).cloned().unwrap_or_default(),
            SlotValues::Interned(interner, values, paths) => {
                let Some(index) = interner.index(path) else {
                    return Ok(UiValue::Null);
                };
                paths[index].check_read_fault()?;
                values.owned(index)
            }
        })
    }

    pub(crate) fn read_text(self, path: PathId) -> Result<Option<&'a str>, crate::expr::EvalError> {
        if let Some(value) = self.staged.and_then(|staged| staged.get(&path)) {
            return Ok(value.as_str());
        }
        Ok(match self.values {
            SlotValues::Dense(values) => values.get(path.0 as usize).and_then(UiValue::as_str),
            SlotValues::Interned(interner, values, paths) => {
                let Some(index) = interner.index(path) else {
                    return Ok(None);
                };
                paths[index].check_read_fault()?;
                values.text(index)
            }
        })
    }
}

data_records! {
    /// Interns data paths, beginning with the locale revision.
    [Clone, Default] pub struct PathInterner {
        ids: FxHashMap<SmolStr, PathId>, names: Vec<Option<(PathId, Option<SmolStr>)>>,
        temporary: FxHashMap<PathId, usize>, free: Vec<usize>, next_temporary: u32,
    }
    /// Ownership of a path in the shared value store.
    [Clone, Copy, PartialEq, Eq, Hash, Default] pub enum PathOrigin {
        /// A host-managed source path.
        #[default]
        Host,
        /// An authored local state path.
        Local,
        /// A path supplied by the token cascade.
        Token,
        /// A path projected by asset resolution.
        Asset
    }
    /// Visibility in declarative expressions and data inspection.
    [Clone, Copy, PartialEq, Eq, Default] pub enum PathPrivacy {
        /// A path visible to public reads and observations.
        #[default]
        Public,
        /// A path protected by the store's privacy boundary.
        Secret
    }
    /// A value with stable equality and hashing for selectors and keyed rows.
    [Clone, PartialEq, Eq, Hash] pub enum ValueKey {
        /// A null collection key.
        Null,
        /// A boolean collection key.
        Bool(bool),
        /// A signed integer collection key.
        I64(i64),
        /// An unsigned integer collection key.
        U64(u64),
        /// A string collection key.
        Str(Arc<str>),
        /// A texture handle used as a collection key.
        Texture(TextureId)
    }
}
impl PathInterner {
    /// Interns a path spelling and returns its stable identifier in this interner.
    pub fn intern(&mut self, path: &str) -> PathId {
        self.id(path).unwrap_or_else(|| self.insert(path, false).0)
    }

    pub(crate) fn insert(&mut self, path: &str, temporary: bool) -> (PathId, usize) {
        self.allocate(Some(path), temporary)
    }

    pub(crate) fn insert_anonymous(&mut self) -> (PathId, usize) {
        self.allocate(None, true)
    }

    fn allocate(&mut self, path: Option<&str>, temporary: bool) -> (PathId, usize) {
        let append = self.names.len() + 1;
        let (id, index) = if temporary {
            assert!(
                self.next_temporary < TEMPORARY_PATH,
                "temporary path IDs exhausted"
            );
            let id = PathId(TEMPORARY_PATH | self.next_temporary);
            self.next_temporary += 1;
            let index = self.free.pop().unwrap_or(append);
            self.temporary.insert(id, index);
            (id, index)
        } else {
            assert!(
                append < TEMPORARY_PATH as usize,
                "permanent path IDs exhausted"
            );
            (PathId(append as u32), append)
        };
        let name = path.map(SmolStr::new);
        if let Some(name) = &name {
            self.ids.insert(name.clone(), id);
        }
        if index == append {
            self.names.push(Some((id, name)));
        } else {
            self.names[index - 1] = Some((id, name));
        }
        (id, index)
    }

    pub(crate) fn remove(&mut self, id: PathId, recycle: bool) -> usize {
        let index = self.index(id).expect("live interned path");
        let (_, name) = self.names[index - 1].take().expect("live path name");
        if let Some(name) = name {
            self.ids.remove(&name);
        }
        if self.temporary.remove(&id).is_some() && recycle {
            self.free.push(index);
        }
        index
    }

    accessors! {
        pub(crate) fn truncate(&mut self, count: usize) -> () = self.names.truncate(count);
        pub(crate) fn temporary_cursor(&self) -> u32 = self.next_temporary;
        pub(crate) fn temporary_since(id: PathId, cursor: u32) -> bool =
            id.0 & TEMPORARY_PATH != 0 && id.0 & !TEMPORARY_PATH >= cursor;
        /// Finds an already interned path by its name.
        pub fn id(&self, path: &str) -> Option<PathId> =
            if path == LOCALE_REV_NAME { Some(PathId::LOCALE_REV) } else { self.ids.get(path).copied() };
        pub(crate) fn index(&self, id: PathId) -> Option<usize> = match id {
            PathId::LOCALE_REV => Some(0),
            PathId(raw) if raw & TEMPORARY_PATH != 0 => self.temporary.get(&id).copied(),
            PathId(raw) => {
                let index = raw as usize;
                let (stored, _) = self.names.get(index - 1)?.as_ref()?;
                (*stored == id).then_some(index)
            }
        };
        /// Returns the spelling of a live path owned by this interner.
        pub fn resolve(&self, id: PathId) -> Option<&str> = {
            let index = self.index(id)?;
            if index == 0 { Some(LOCALE_REV_NAME) } else { self.names[index - 1].as_ref()?.1.as_deref() }
        };
        pub(crate) fn entries(&self) -> impl Iterator<Item = (usize, PathId, &str)> =
            std::iter::once((0, PathId::LOCALE_REV, LOCALE_REV_NAME)).chain(
                self.names.iter().enumerate().filter_map(|(index, entry)| {
                    let (id, name) = entry.as_ref()?;
                    Some((index + 1, *id, name.as_deref()?))
                })
            );
    }
}

pub(crate) fn row_key(row: &UiValue, key: &str) -> Option<ValueKey> {
    let value = if key == "self" && !matches!(row, UiValue::Object(_)) {
        row
    } else {
        row_field(row, key)?
    };
    ValueKey::try_from(value)
        .ok()
        .filter(|key| *key != ValueKey::Null)
}

pub(crate) fn row_field<'a>(row: &'a UiValue, field: &str) -> Option<&'a UiValue> {
    if field.is_empty() {
        return Some(row);
    }
    field.split('.').try_fold(row, |value, field| {
        let UiValue::Object(fields) = value else {
            return None;
        };
        fields.get(field)
    })
}

pub(crate) fn unique_row_index(rows: &[UiValue], key_field: &str, key: &ValueKey) -> Option<usize> {
    let mut matches = rows.iter().enumerate().filter_map(|(index, row)| {
        (row_key(row, key_field).as_ref() == Some(key)).then_some(index)
    });
    let index = matches.next()?;
    matches.next().is_none().then_some(index)
}

pub(crate) fn replace_row_field(row: &mut UiValue, field: &str, value: UiValue) -> bool {
    let mut parent = row;
    let mut fields = field.split('.').peekable();
    while let Some(field) = fields.next() {
        let UiValue::Object(object) = parent else {
            return false;
        };
        let object = Arc::make_mut(object);
        if fields.peek().is_none() {
            object.insert(field.into(), value);
            return true;
        }
        let Some(child) = object.get_mut(field) else {
            return false;
        };
        parent = child;
    }
    false
}

pub(crate) fn valid_layout_length(value: &UiValue, allow_auto: bool) -> bool {
    match value {
        UiValue::Length(Length::Auto) => allow_auto,
        UiValue::Length(_) => value.length().is_some(),
        UiValue::Str(text) => crate::expr::valid_calc_length(text),
        _ => false,
    }
}

pub(crate) fn value_is_finite(value: &UiValue) -> bool {
    if !matches!(value, UiValue::List(_) | UiValue::Object(_)) {
        return finite_leaf(value);
    }
    let mut pending = smallvec::SmallVec::<[_; 8]>::new();
    pending.push(value);
    while let Some(value) = pending.pop() {
        match value {
            UiValue::List(values) => pending.extend(values.iter()),
            UiValue::Object(fields) => pending.extend(fields.values()),
            value if !finite_leaf(value) => return false,
            _ => {}
        }
    }
    true
}

fn finite_leaf(value: &UiValue) -> bool {
    match value {
        UiValue::F64(value) => value.is_finite(),
        UiValue::Vec2(value) => value.iter().all(|channel| channel.is_finite()),
        UiValue::Vec3(value) => value.iter().all(|channel| channel.is_finite()),
        UiValue::Vec4(value) => value.iter().all(|channel| channel.is_finite()),
        UiValue::Color(value) => value.to_array().into_iter().all(f32::is_finite),
        UiValue::Length(value) => length_payload(*value).1.is_finite(),
        _ => true,
    }
}

pub(crate) fn values_equal(left: &UiValue, right: &UiValue) -> bool {
    use UiValue::*;

    let mut pending = smallvec::SmallVec::<[_; 8]>::new();
    pending.push((left, right));
    while let Some((left, right)) = pending.pop() {
        let equal = match (left, right) {
            (F64(left), F64(right)) => left.to_bits() == right.to_bits(),
            (Vec2(left), Vec2(right)) => left.map(f32::to_bits) == right.map(f32::to_bits),
            (Vec3(left), Vec3(right)) => left.map(f32::to_bits) == right.map(f32::to_bits),
            (Vec4(left), Vec4(right)) => left.map(f32::to_bits) == right.map(f32::to_bits),
            (Color(left), Color(right)) => {
                left.to_array().map(f32::to_bits) == right.to_array().map(f32::to_bits)
            }
            (Length(left), Length(right)) => {
                let (left_edge, left_amount) = length_payload(*left);
                let (right_edge, right_amount) = length_payload(*right);
                discriminant(left) == discriminant(right)
                    && left_edge == right_edge
                    && left_amount.to_bits() == right_amount.to_bits()
            }
            (List(left), List(right)) if !Arc::ptr_eq(left, right) => {
                if left.len() != right.len() {
                    return false;
                }
                pending.extend(left.iter().zip(right.iter()));
                true
            }
            (Object(left), Object(right)) if !Arc::ptr_eq(left, right) => {
                if left.len() != right.len() {
                    return false;
                }
                for ((left_key, left), (right_key, right)) in left.iter().zip(right.iter()) {
                    if left_key != right_key {
                        return false;
                    }
                    pending.push((left, right));
                }
                true
            }
            (List(..), List(..)) | (Object(..), Object(..)) => true,
            _ => left == right,
        };
        if !equal {
            return false;
        }
    }
    true
}

pub(crate) fn computed_values_equal(left: &UiValue, right: &UiValue) -> bool {
    use fret_core::layout::CalcLengths;

    match (left, right) {
        // Typed length calculations use a bounded list carrier.
        (UiValue::List(a), UiValue::List(b)) => {
            Arc::ptr_eq(a, b)
                || CalcLengths::is_expression(left)
                    && CalcLengths::is_expression(right)
                    && values_equal(left, right)
        }
        (UiValue::Object(left), UiValue::Object(right)) => Arc::ptr_eq(left, right),
        _ => values_equal(left, right),
    }
}

fn length_payload(length: Length) -> (Option<fret_core::layout::SafeEdge>, f32) {
    match length {
        Length::Auto | Length::MinContent | Length::MaxContent | Length::Calc(_) => (None, 0.0),
        Length::Px(value)
        | Length::Percent(value)
        | Length::Vw(value)
        | Length::Vh(value)
        | Length::Vmin(value)
        | Length::Vmax(value)
        | Length::Rem(value) => (None, value),
        Length::SafeInset(edge, value) => (Some(edge), value),
    }
}
/// Namespace prefix for local paths in a mount, such as `mod.inventory`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountId(pub SmolStr);
impl MountId {
    accessors! {
        /// Prefixes a local path with this mount namespace.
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
    /// Returns the underlying interned path identifier.
    pub const fn id(self) -> PathId {
        self.0
    }
}

macro_rules! value_kinds {
    ($($(#[$doc:meta])* $kind:ident => $author:literal, $storage:literal $(| $alias:literal)*);+ $(;)?) => {
        /// The storage representation shared by codecs for the same value variant.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ValueKind { $($(#[$doc])* $kind),+ }
        impl From<&UiValue> for ValueKind {
            fn from(value: &UiValue) -> Self {
                match value { $(UiValue::$kind { .. } => Self::$kind),+ }
            }
        }
        impl ValueKind {
            pub(crate) const fn author_type_name(self) -> &'static str {
                match self { $(Self::$kind => $author),+ }
            }

            pub(crate) fn from_author_type_name(name: &str) -> Option<Self> {
                match name {
                    $($author => Some(Self::$kind),)+
                    _ => None,
                }
            }

            pub(crate) const fn storage_name(self) -> &'static str {
                match self { $(Self::$kind => $storage),+ }
            }

            pub(crate) fn named(name: &str) -> Option<Self> {
                match name {
                    $($storage $(| $alias)* => Some(Self::$kind),)+
                    _ => None,
                }
            }
        }
    };
}
value_kinds!(
    /// Absence of a value.
    Null => "Null", "null";
    /// A boolean.
    Bool => "Bool", "bool";
    /// A signed 64-bit integer.
    I64 => "Int", "int" | "i32" | "i64";
    /// An unsigned 64-bit integer.
    U64 => "u64", "u64" | "usize";
    /// A double-precision number.
    F64 => "Number", "float" | "f32" | "f64";
    /// Two single-precision components.
    Vec2 => "Vec2", "vec2";
    /// Three single-precision components.
    Vec3 => "Vec3", "vec3";
    /// Four single-precision components.
    Vec4 => "Vec4", "vec4";
    /// A linear RGBA color.
    Color => "Color", "color";
    /// A logical layout length.
    Length => "Length", "length";
    /// A UTF-8 string.
    Str => "String", "string" | "str";
    /// A retained texture handle.
    Texture => "Texture", "texture";
    /// An ordered collection of values.
    List => "List<Value?>", "list";
    /// A map from string keys to values.
    Object => "Object", "object";
);
mod private {
    use super::{UiValue, UiValueCodec};

    pub trait Sealed {
        fn borrow_text(_: &str) -> Option<<Self as UiValueCodec>::Borrowed<'_>>
        where
            Self: UiValueCodec,
        {
            None
        }

        fn borrow_scalar<'a>(_: UiValue) -> Option<<Self as UiValueCodec>::Borrowed<'a>>
        where
            Self: UiValueCodec,
        {
            None
        }
    }
}

/// Converts a supported Rust type to and from its canonical value variant.
pub trait UiValueCodec: private::Sealed + Sized {
    /// Runtime kind carried by this codec.
    const KIND: ValueKind;
    /// A zero-copy view, or the decoded value itself for scalar and fixed-size types.
    type Borrowed<'a>;
    /// Returns `None` if the value cannot be represented by the storage kind.
    fn encode(self) -> Option<UiValue>;
    /// Decodes an owned value when the representation matches the codec.
    fn decode(value: &UiValue) -> Option<Self>;
    /// Borrows the value in the codec's native representation.
    fn borrow(value: &UiValue) -> Option<Self::Borrowed<'_>>;
}

pub(crate) fn borrow_stored_text<T: UiValueCodec>(text: &str) -> Option<T::Borrowed<'_>> {
    T::borrow_text(text)
}

pub(crate) fn borrow_stored_scalar<'a, T: UiValueCodec>(value: UiValue) -> Option<T::Borrowed<'a>> {
    T::borrow_scalar(value)
}

macro_rules! codec {
    ($ty:ty, $variant:ident, $owned:ident => $encode:expr, $inner:ident => $decode:expr,
        $lifetime:lifetime, $borrowed:ty => $project:expr $(, $stored:item)?) => {
        impl private::Sealed for $ty {
            $($stored)?
        }
        impl UiValueCodec for $ty {
            const KIND: ValueKind = ValueKind::$variant;
            type Borrowed<$lifetime> = $borrowed;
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
            fn borrow(value: &UiValue) -> Option<Self::Borrowed<'_>> {
                match value {
                    UiValue::$variant($inner) => $project,
                    _ => None,
                }
            }
        }
    };
    ($ty:ty, $variant:ident, $owned:ident => $encode:expr, $inner:ident => $decode:expr) => {
        codec!($ty, $variant, $owned => $encode, $inner => $decode, 'a, $ty => $decode,
            fn borrow_scalar<'a>(value: UiValue) -> Option<<Self as UiValueCodec>::Borrowed<'a>> {
                <Self as UiValueCodec>::decode(&value)
            }
        );
    };
    ($($ty:ty => $variant:ident),+ $(,)?) => {
        $(codec!($ty, $variant, value => value, value => Some(*value));)+
    };
}
macro_rules! text_codec {
    ($ty:ty, $owned:ident => $encode:expr, $inner:ident => $decode:expr) => {
        codec!($ty, Str, $owned => $encode, $inner => $decode, 'a, &'a str => Some($inner.as_ref()),
            fn borrow_text(text: &str) -> Option<<Self as UiValueCodec>::Borrowed<'_>> {
                Some(text)
            }
        );
    };
}
codec!(bool => Bool, i64 => I64, f64 => F64, [f32; 2] => Vec2, [f32; 3] => Vec3, [f32; 4] => Vec4);
codec!(Color => Color, Length => Length, TextureId => Texture);
codec!(i32, I64, value => i64::from(value), value => i32::try_from(*value).ok());
codec!(f32, F64, value => f64::from(value), value => {
    let narrowed = *value as f32;
    (!value.is_finite() || narrowed.is_finite()).then_some(narrowed)
});
text_codec!(Arc<str>, value => value, value => Some(Arc::clone(value)));
text_codec!(SmolStr, value => Arc::from(value), value => Some(SmolStr::from(Arc::clone(value))));
text_codec!(String, value => Arc::from(value), value => Some(value.to_string()));
codec!(u32, I64, value => i64::from(value), value => u32::try_from(*value).ok());
codec!(Arc<[UiValue]>, List, value => value, value => Some(Arc::clone(value)),
    'a, &'a [UiValue] => Some(value.as_ref()));

/// The map held by a [`UiValue::Object`].
pub type UiObject = std::collections::BTreeMap<SmolStr, UiValue>;

codec!(Arc<UiObject>, Object, value => value, value => Some(Arc::clone(value)),
    'a, &'a UiObject => Some(value.as_ref()));

impl private::Sealed for Option<Arc<str>> {
    fn borrow_text(text: &str) -> Option<<Self as UiValueCodec>::Borrowed<'_>> {
        Some(Some(text))
    }
}
impl UiValueCodec for Option<Arc<str>> {
    const KIND: ValueKind = ValueKind::Str;
    type Borrowed<'a> = Option<&'a str>;

    fn encode(self) -> Option<UiValue> {
        Some(self.map_or(UiValue::Null, UiValue::Str))
    }

    fn decode(value: &UiValue) -> Option<Self> {
        match value {
            UiValue::Null => Some(None),
            UiValue::Str(value) => Some(Some(Arc::clone(value))),
            _ => None,
        }
    }

    fn borrow(value: &UiValue) -> Option<Self::Borrowed<'_>> {
        match value {
            UiValue::Null => Some(None),
            UiValue::Str(value) => Some(Some(value.as_ref())),
            _ => None,
        }
    }
}

impl private::Sealed for () {}
impl UiValueCodec for () {
    const KIND: ValueKind = ValueKind::Null;
    type Borrowed<'a> = Self;

    fn encode(self) -> Option<UiValue> {
        Some(UiValue::Null)
    }

    fn decode(value: &UiValue) -> Option<Self> {
        matches!(value, UiValue::Null).then_some(())
    }

    fn borrow(value: &UiValue) -> Option<Self::Borrowed<'_>> {
        Self::decode(value)
    }
}

macro_rules! unsigned_codecs {
    ($($ty:ty),+) => {$ (
        impl private::Sealed for $ty {}
        impl UiValueCodec for $ty {
            const KIND: ValueKind = ValueKind::U64;
            type Borrowed<'a> = Self;
            fn encode(self) -> Option<UiValue> { u64::try_from(self).ok().map(UiValue::U64) }
            fn decode(value: &UiValue) -> Option<Self> { Self::try_from(value.as_u64()?).ok() }
            fn borrow(value: &UiValue) -> Option<Self::Borrowed<'_>> { Self::decode(value) }
        }
    )+};
}

unsigned_codecs!(u64, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{0:?} cannot be used as a selector or row key")]
/// The source value kind cannot serve as a collection key.
pub struct ValueKeyError(pub ValueKind);
impl TryFrom<&UiValue> for ValueKey {
    type Error = ValueKeyError;
    fn try_from(value: &UiValue) -> Result<Self, Self::Error> {
        const I64_RANGE: std::ops::Range<f64> = i64::MIN as f64..-(i64::MIN as f64);
        Ok(match value {
            UiValue::Null => Self::Null,
            UiValue::Bool(value) => Self::Bool(*value),
            UiValue::I64(value) => Self::I64(*value),
            UiValue::U64(value) => Self::U64(*value),
            UiValue::F64(value) if value.fract() == 0.0 && I64_RANGE.contains(value) => {
                Self::I64(*value as i64)
            }
            UiValue::Str(value) => Self::Str(Arc::clone(value)),
            UiValue::Texture(value) => Self::Texture(*value),
            _ => return Err(ValueKeyError(value.into())),
        })
    }
}

impl ValueKey {
    pub(crate) fn selector_key(value: &UiValue) -> Result<Self, ValueKeyError> {
        match value {
            UiValue::U64(value) => Ok(i64::try_from(*value).map_or(Self::U64(*value), Self::I64)),
            UiValue::F64(value)
                if (9223372036854775808.0..18446744073709551616.0).contains(value) =>
            {
                Ok(Self::U64(*value as u64))
            }
            _ => Self::try_from(value),
        }
    }
}
