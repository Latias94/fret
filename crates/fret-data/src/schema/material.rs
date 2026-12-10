use super::{UniformDescriptor, UniformSemantic, UniformType};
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

    pub(crate) fn from_descriptor(descriptor: &UniformDescriptor) -> Self {
        Self {
            kind: descriptor.kind,
            color: descriptor.semantic == Some(UniformSemantic::LinearRgba),
            offset: descriptor.offset as usize,
        }
    }

    fn size(self) -> usize {
        match self.kind {
            UniformType::Float | UniformType::U32 => 4,
            UniformType::Vec2 => 8,
            UniformType::Vec3 => 12,
            UniformType::Vec4 => 16,
        }
    }

    pub(crate) fn end(self) -> usize {
        self.offset + self.size()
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
        let end = self.end();
        let (lanes, _) = bytes[self.offset..end].as_chunks_mut::<4>();
        for (lane, word) in lanes.iter_mut().zip(self.words(value).unwrap_or_default()) {
            *lane = word.to_le_bytes();
        }
        end
    }
}
