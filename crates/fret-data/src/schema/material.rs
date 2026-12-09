use super::UniformType;
#[cfg(feature = "source")]
use super::{UniformDescriptor, WireValue};
use crate::UiValue;

/// A validated reflected field, encoded in an internal property key after linking.
#[derive(Clone, Copy)]
pub(crate) struct UniformField {
    kind: UniformType,
    color: bool,
    offset: usize,
}

impl UniformField {
    const PREFIX: &str = "@material-uniform:";

    #[cfg(feature = "source")]
    pub(crate) fn reflected(uniform: &UniformDescriptor) -> Self {
        Self {
            kind: uniform.kind,
            color: uniform.semantic.is_some(),
            offset: uniform.offset as usize,
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn type_name(self) -> &'static str {
        match (self.kind, self.color) {
            (UniformType::Float, _) => "Number",
            (UniformType::Vec2, _) => "Vec2",
            (UniformType::Vec3, _) => "Vec3",
            (UniformType::Vec4, false) => "Vec4",
            (UniformType::Vec4, true) => "Color",
            (UniformType::U32, _) => "u32",
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn key(self) -> String {
        format!("{}{}:{}", Self::PREFIX, self.type_name(), self.offset)
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        let (kind, offset) = key.strip_prefix(Self::PREFIX)?.split_once(':')?;
        let (kind, color) = match kind {
            "Number" => (UniformType::Float, false),
            "Vec2" => (UniformType::Vec2, false),
            "Vec3" => (UniformType::Vec3, false),
            "Vec4" => (UniformType::Vec4, false),
            "Color" => (UniformType::Vec4, true),
            "u32" => (UniformType::U32, false),
            _ => return None,
        };
        let offset: usize = offset.parse().ok()?;
        let field = Self {
            kind,
            color,
            offset,
        };
        (offset <= 64 - field.size() && offset.is_multiple_of(field.size().next_power_of_two()))
            .then_some(field)
    }

    fn size(self) -> usize {
        match self.kind {
            UniformType::Float | UniformType::U32 => 4,
            UniformType::Vec2 => 8,
            UniformType::Vec3 => 12,
            UniformType::Vec4 => 16,
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn vector(self, components: &[f32]) -> Option<UiValue> {
        match (self.kind, self.color, components) {
            (UniformType::Vec2, _, &[x, y]) => Some(UiValue::Vec2([x, y])),
            (UniformType::Vec3, _, &[x, y, z]) => Some(UiValue::Vec3([x, y, z])),
            (UniformType::Vec4, false, &[x, y, z, w]) => Some(UiValue::Vec4([x, y, z, w])),
            _ => None,
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn initial(self, default: Option<&WireValue>) -> Option<UiValue> {
        let components = match default {
            Some(WireValue::Number(value)) => {
                return if self.kind == UniformType::U32 {
                    Some(UiValue::U64(u32::try_from(value.signed()?).ok()?.into()))
                } else {
                    Some(UiValue::F64(value.get()))
                };
            }
            Some(WireValue::Array(values)) => {
                let mut components = [0.; 4];
                for (component, value) in components.iter_mut().zip(values) {
                    let WireValue::Number(value) = value else {
                        return None;
                    };
                    *component = value.get() as f32;
                }
                components
            }
            None => [0.; 4],
            _ => return None,
        };
        Some(match self.kind {
            UniformType::Float => UiValue::F64(0.),
            UniformType::U32 => UiValue::U64(0),
            UniformType::Vec4 if self.color => {
                let [r, g, b, a] = components;
                UiValue::Color(fret_render::Color::from_linear(r, g, b, a))
            }
            _ => self.vector(&components[..self.size() / 4])?,
        })
    }

    pub(crate) fn accepts(self, value: &UiValue) -> bool {
        self.words(value).is_some()
    }

    fn words(self, value: &UiValue) -> Option<[u32; 4]> {
        if self.kind == UniformType::U32 {
            let bits = match value {
                UiValue::I64(value) => u32::try_from(*value).ok()?,
                UiValue::U64(value) => u32::try_from(*value).ok()?,
                _ => return None,
            };
            return Some([bits, 0, 0, 0]);
        }
        let components = match (self.kind, self.color, value) {
            (UniformType::Float, _, UiValue::I64(value)) => [*value as f32, 0., 0., 0.],
            (UniformType::Float, _, UiValue::F64(value)) => [*value as f32, 0., 0., 0.],
            (UniformType::Vec2, _, UiValue::Vec2([x, y])) => [*x, *y, 0., 0.],
            (UniformType::Vec3, _, UiValue::Vec3([x, y, z])) => [*x, *y, *z, 0.],
            (UniformType::Vec4, false, UiValue::Vec4(value)) => *value,
            (UniformType::Vec4, true, UiValue::Color(value)) => {
                [value.r, value.g, value.b, value.a]
            }
            _ => return None,
        };
        components
            .into_iter()
            .all(f32::is_finite)
            .then(|| components.map(f32::to_bits))
    }

    pub(crate) fn pack(self, value: &UiValue, bytes: &mut [u8; 64]) -> usize {
        let end = self.offset + self.size();
        let (lanes, _) = bytes[self.offset..end].as_chunks_mut::<4>();
        for (lane, word) in lanes.iter_mut().zip(self.words(value).unwrap_or_default()) {
            *lane = word.to_le_bytes();
        }
        end
    }
}
