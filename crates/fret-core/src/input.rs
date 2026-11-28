//! Host-agnostic input events, change provenance, `UiAction` queue, and 3D raycast projection.

use std::{collections::BTreeMap, sync::Arc};

use fret_render::{Color, TextureId};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use thiserror::Error;

use crate::{layout::Length, tree::NodeId};

/// Interned action identifier emitted by interactive UI nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ActionId(pub u32);

#[derive(Debug, Default, Clone)]
struct Names {
    ids: FxHashMap<SmolStr, u32>,
    names: Vec<SmolStr>,
}

impl Names {
    fn intern(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.names.len() as u32;
        let name = SmolStr::new(name);
        self.ids.insert(name.clone(), id);
        self.names.push(name);
        id
    }

    fn resolve(&self, id: u32) -> Option<&str> {
        self.names.get(id as usize).map(SmolStr::as_str)
    }
}

/// Interns action names into stable identifiers.
#[derive(Debug, Default, Clone)]
pub struct ActionInterner(Names);

impl ActionInterner {
    pub fn intern(&mut self, name: &str) -> ActionId {
        ActionId(self.0.intern(name))
    }

    pub fn resolve(&self, id: ActionId) -> Option<&str> {
        self.0.resolve(id.0)
    }
}

/// Interned data path. The data store owns the interning table and the value slots.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathId(pub u32);

impl PathId {
    pub const LOCALE_REV: Self = Self(0);
}

/// Interns data paths in dense slots, beginning with the locale revision.
#[derive(Debug, Clone)]
pub struct PathInterner(Names);

impl Default for PathInterner {
    fn default() -> Self {
        let mut names = Names::default();
        names.intern("$locale.rev");
        Self(names)
    }
}

impl PathInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, path: &str) -> PathId {
        PathId(self.0.intern(path))
    }

    pub fn id(&self, path: &str) -> Option<PathId> {
        self.0.ids.get(path).copied().map(PathId)
    }

    pub fn resolve(&self, id: PathId) -> Option<&str> {
        self.0.resolve(id.0)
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

    pub(crate) fn length(&self) -> Option<Length> {
        match self {
            Self::Length(value) => Some(*value),
            Self::Null => Some(Length::Auto),
            Self::Str(value) if value.as_ref() == "auto" => Some(Length::Auto),
            value => value.pixel_scalar().map(Length::Px),
        }
    }
}

/// The storage representation of a value, shared by codecs for the same variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Null,
    Bool,
    I64,
    F64,
    Vec2,
    Vec3,
    Vec4,
    Color,
    Length,
    Str,
    Texture,
    List,
    Object,
}

impl From<&UiValue> for ValueKind {
    fn from(value: &UiValue) -> Self {
        match value {
            UiValue::Null => Self::Null,
            UiValue::Bool(_) => Self::Bool,
            UiValue::I64(_) => Self::I64,
            UiValue::F64(_) => Self::F64,
            UiValue::Vec2(_) => Self::Vec2,
            UiValue::Vec3(_) => Self::Vec3,
            UiValue::Vec4(_) => Self::Vec4,
            UiValue::Color(_) => Self::Color,
            UiValue::Length(_) => Self::Length,
            UiValue::Str(_) => Self::Str,
            UiValue::Texture(_) => Self::Texture,
            UiValue::List(_) => Self::List,
            UiValue::Object(_) => Self::Object,
        }
    }
}

mod private {
    pub trait Sealed {}
}

/// Converts a supported Rust type to and from its canonical value variant.
pub trait UiValueCodec: private::Sealed + Sized {
    const KIND: ValueKind;

    fn encode(self) -> UiValue;
    fn decode(value: &UiValue) -> Option<Self>;
}

macro_rules! codec {
    ($ty:ty, $variant:ident, $owned:ident => $encode:expr, $inner:ident => $decode:expr) => {
        impl private::Sealed for $ty {}

        impl UiValueCodec for $ty {
            const KIND: ValueKind = ValueKind::$variant;

            fn encode(self) -> UiValue {
                let $owned = self;
                UiValue::$variant($encode)
            }

            fn decode(value: &UiValue) -> Option<Self> {
                match value {
                    UiValue::$variant($inner) => $decode,
                    _ => None,
                }
            }
        }
    };
    ($ty:ty, $variant:ident) => {
        codec!($ty, $variant, value => value, value => Some(*value));
    };
}

codec!(bool, Bool);
codec!(i64, I64);
codec!(f64, F64);
codec!([f32; 2], Vec2);
codec!([f32; 3], Vec3);
codec!([f32; 4], Vec4);
codec!(Color, Color);
codec!(Length, Length);
codec!(TextureId, Texture);
codec!(i32, I64, value => i64::from(value), value => i32::try_from(*value).ok());
codec!(f32, F64, value => f64::from(value), value => {
    let narrowed = *value as f32;
    (!value.is_finite() || narrowed.is_finite()).then_some(narrowed)
});
codec!(Arc<str>, Str, value => value, value => Some(Arc::clone(value)));
codec!(SmolStr, Str, value => Arc::from(value), value => Some(SmolStr::from(Arc::clone(value))));

/// A value with stable equality and hashing for selectors and keyed rows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ValueKey {
    Null,
    Bool(bool),
    I64(i64),
    Str(Arc<str>),
    Texture(TextureId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{0:?} cannot be used as a selector or row key")]
pub struct ValueKeyError(pub ValueKind);

impl TryFrom<&UiValue> for ValueKey {
    type Error = ValueKeyError;

    fn try_from(value: &UiValue) -> Result<Self, Self::Error> {
        Ok(match value {
            UiValue::Null => Self::Null,
            UiValue::Bool(value) => Self::Bool(*value),
            UiValue::I64(value) => Self::I64(*value),
            UiValue::F64(value)
                if value.fract() == 0.0
                    && (i64::MIN as f64..-(i64::MIN as f64)).contains(value) =>
            {
                Self::I64(*value as i64)
            }
            UiValue::Str(value) => Self::Str(Arc::clone(value)),
            UiValue::Texture(value) => Self::Texture(*value),
            _ => return Err(ValueKeyError(value.into())),
        })
    }
}

/// Gamepad/keyboard directional navigation inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Causality source tagging UI actions and mutations (supports Undo/telemetry/modality).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChangeSource {
    Mouse,
    Touch,
    Gamepad,
    Keyboard,
    #[default]
    Programmatic,
    Agent,
}

/// Two-phase edit lifecycle enabling Undo/Redo coalescing across continuous drags (`ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EditPhase {
    Begin,
    Live,
    #[default]
    Commit,
    Cancel,
}

/// When a two-way property sends its committed value to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitPolicy {
    #[default]
    Change,
    Blur,
    Enter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteBinding {
    pub path: PathId,
    pub commit: CommitPolicy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValueEdit {
    pub value: UiValue,
    pub phase: EditPhase,
    pub trigger: CommitPolicy,
    pub source_kind: ChangeSource,
}

/// Host-agnostic UI input event (2D screen, 3D raycast-projected, keyboard, IME, and gamepad).
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    PointerMove { x: f32, y: f32 },
    PointerDown { x: f32, y: f32, button: u8 },
    PointerUp { x: f32, y: f32, button: u8 },
    Wheel { dx: f32, dy: f32 },
    Navigate(NavDirection),
    Confirm,
    Cancel,
    TextCommit(SmolStr),
}

/// Action emitted by UI interaction for the host engine to consume at a deterministic frame point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiAction {
    Trigger {
        source: NodeId,
        action: ActionId,
        source_kind: ChangeSource,
    },
    SetPath {
        source: NodeId,
        path: PathId,
        value: UiValue,
        phase: EditPhase,
        source_kind: ChangeSource,
    },
}

/// 3D picking ray in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray3 {
    pub origin: [f32; 3],
    pub dir: [f32; 3],
}

/// Finite 3D world-space UI quad used for diegetic raycast hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldUiQuad {
    pub origin: [f32; 3],
    pub right: [f32; 3],
    pub down: [f32; 3],
    pub width_px: f32,
    pub height_px: f32,
    pub pixels_per_unit: f32,
}

/// Projects a 3D ray onto a finite UI quad in world space and returns local logical pixel coordinates.
pub fn ray_plane_to_ui_point(ray: Ray3, quad: WorldUiQuad) -> Option<(f32, f32)> {
    if quad.pixels_per_unit <= 0.0 || quad.width_px <= 0.0 || quad.height_px <= 0.0 {
        return None;
    }

    let normal = cross(quad.right, quad.down);
    let denom = dot(ray.dir, normal);
    if denom.abs() < 1e-6 {
        return None;
    }

    let diff = sub(quad.origin, ray.origin);
    let t = dot(diff, normal) / denom;
    if t < 0.0 {
        return None;
    }

    let hit = [
        ray.origin[0] + ray.dir[0] * t,
        ray.origin[1] + ray.dir[1] * t,
        ray.origin[2] + ray.dir[2] * t,
    ];
    let local = sub(hit, quad.origin);
    let world_w = quad.width_px / quad.pixels_per_unit;
    let world_h = quad.height_px / quad.pixels_per_unit;

    let u = dot(local, quad.right) / world_w + 0.5;
    let v = dot(local, quad.down) / world_h + 0.5;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some((u * quad.width_px, v * quad.height_px))
    } else {
        None
    }
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_keys_share_numeric_and_string_equality() {
        let text = Arc::<str>::from("row");
        let value = text.clone().encode();
        assert_eq!(ValueKey::try_from(&value), Ok(ValueKey::Str(text)));
        assert_eq!(ValueKey::try_from(&1.0_f64.encode()), Ok(ValueKey::I64(1)));
        assert_eq!(
            ValueKey::try_from(&1.5_f64.encode()),
            Err(ValueKeyError(ValueKind::F64))
        );
    }

    #[test]
    fn codecs_use_canonical_value_variants() {
        assert_eq!(i32::KIND, ValueKind::I64);
        assert_eq!(i32::decode(&7_i32.encode()), Some(7));
        assert_eq!(i32::decode(&UiValue::I64(i64::MAX)), None);
        assert_eq!(f32::decode(&UiValue::F64(f64::MAX)), None);
        assert_eq!(bool::decode(&UiValue::Null), None);

        let text = Arc::<str>::from("row");
        let value = text.clone().encode();
        assert!(Arc::ptr_eq(&text, &Arc::<str>::decode(&value).unwrap()));
    }

    #[test]
    fn ray_plane_projects_3d_ray_into_ui_pixels() {
        let quad = WorldUiQuad {
            origin: [0.0, 0.0, -2.0],
            right: [1.0, 0.0, 0.0],
            down: [0.0, -1.0, 0.0],
            width_px: 400.0,
            height_px: 200.0,
            pixels_per_unit: 100.0,
        };
        let hit = ray_plane_to_ui_point(
            Ray3 {
                origin: [0.0, 0.0, 0.0],
                dir: [0.0, 0.0, -1.0],
            },
            quad,
        );
        assert_eq!(hit, Some((200.0, 100.0)));

        let miss = ray_plane_to_ui_point(
            Ray3 {
                origin: [5.0, 0.0, 0.0],
                dir: [0.0, 0.0, -1.0],
            },
            quad,
        );
        assert_eq!(miss, None);
    }
}
