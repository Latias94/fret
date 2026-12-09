use crate::{
    DirtyFlags, NodeId, NodeKind, UiTree, UiValue, tree::MaterialParameters, value::update,
};

use super::{AnimationPlayer, MotionProperty, Sample};

const EMPTY_PAYLOAD: MaterialParameters = MaterialParameters {
    bytes: [0; 64],
    len: 0,
};

/// A typed field in the 64-byte custom material payload.
///
/// `.fret` names a field by type and byte offset, such as `material-param.float.0`
/// or `material-param.vec4.16`. The shader and authoring both use the same offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MaterialParam {
    offset: u8,
    components: u8,
}

impl MaterialParam {
    /// Selects a scalar field at a four-byte-aligned offset within the payload.
    pub const fn float(offset: u8) -> Option<Self> {
        Self::new(offset, 1)
    }

    /// Selects a four-component field at a 16-byte-aligned offset within the payload.
    pub const fn vec4(offset: u8) -> Option<Self> {
        Self::new(offset, 4)
    }

    const fn new(offset: u8, components: u8) -> Option<Self> {
        let bytes = components * 4;
        if offset <= 64 - bytes && offset.is_multiple_of(bytes) {
            Some(Self { offset, components })
        } else {
            None
        }
    }

    /// Returns the start of the field as a byte offset from the payload base.
    pub const fn byte_offset(self) -> u8 {
        self.offset
    }

    /// Parses `material-param.float.N` or `material-param.vec4.N` with an aligned decimal byte offset.
    pub fn from_name(name: &str) -> Option<Self> {
        let (kind, offset) = name.strip_prefix("material-param.")?.split_once('.')?;
        if (offset.len() > 1 && offset.starts_with('0'))
            || !offset.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let offset = offset.parse().ok()?;
        match kind {
            "float" => Self::float(offset),
            "vec4" => Self::vec4(offset),
            _ => None,
        }
    }

    /// Tests whether the value can be encoded as finite components, including a null reset.
    pub fn accepts(self, value: &UiValue) -> bool {
        self.sample(value).is_some()
    }

    /// Validates an authored value and parses quoted four-number vector literals.
    pub fn authored_value(self, value: &UiValue) -> Option<UiValue> {
        if let (4, UiValue::Str(text)) = (self.components, value) {
            let mut parts = text.split_ascii_whitespace();
            let mut vector = [0.0; 4];
            for component in &mut vector {
                *component = parts.next()?.parse().ok()?;
            }
            return (parts.next().is_none() && vector.into_iter().all(f32::is_finite))
                .then_some(UiValue::Vec4(vector));
        }
        self.accepts(value).then(|| value.clone())
    }

    pub(super) fn sample(self, value: &UiValue) -> Option<Sample> {
        let sample = match (self.components, value) {
            (_, UiValue::Null) => [0.0; 4],
            (1, UiValue::I64(value)) => super::scalar(*value as f32),
            (1, UiValue::F64(value)) => super::scalar(*value as f32),
            (4, UiValue::Vec4(value)) => *value,
            _ => return None,
        };
        sample.into_iter().all(f32::is_finite).then_some(sample)
    }

    pub(super) fn read(self, payload: &MaterialParameters) -> Sample {
        let start = usize::from(self.offset);
        let mut value = [0.0; 4];
        for (index, component) in value.iter_mut().take(self.components.into()).enumerate() {
            let offset = start + index * 4;
            if offset + 4 <= usize::from(payload.len) {
                let bytes = std::array::from_fn(|i| payload.bytes[offset + i]);
                *component = super::finite(f32::from_le_bytes(bytes));
            }
        }
        value
    }

    pub(super) fn channel_mask(self) -> u16 {
        ((1 << self.components) - 1) << (self.offset / 4)
    }

    fn write(self, payload: &mut MaterialParameters, sample: Sample) -> bool {
        if !sample.into_iter().all(f32::is_finite) {
            return false;
        }
        let start = usize::from(self.offset);
        let len = usize::from(self.components) * 4;
        let (components, _) = payload.bytes[start..start + len].as_chunks_mut::<4>();
        let old_len = payload.len;
        payload.len = old_len.max(self.offset + len as u8);
        let mut changed = payload.len != old_len;
        for (slot, value) in components.iter_mut().zip(sample) {
            let value = value.to_le_bytes();
            if *slot != value {
                *slot = value;
                changed = true;
            }
        }
        changed
    }
}

#[derive(Debug)]
pub(super) struct MaterialPlayback {
    base: MaterialParameters,
    channels: u16,
}

impl AnimationPlayer {
    pub(super) fn capture_material_base(&mut self, tree: &mut UiTree, id: NodeId) {
        let channels = self.animation.tracks.iter().fold(0, |channels, track| {
            if let MotionProperty::MaterialParam(param) = track.property {
                channels | param.channel_mask()
            } else {
                channels
            }
        });
        if channels != 0 {
            tree.prepare_material_payload(id);
            self.material = Some(Box::new(MaterialPlayback {
                base: tree.material_parameters[id],
                channels,
            }));
        }
    }

    fn update_material_base(
        &mut self,
        payload: &mut MaterialParameters,
        update_base: impl FnOnce(&mut MaterialParameters) -> bool,
    ) -> Option<bool> {
        let state = self.material.as_deref_mut()?;
        if !update_base(&mut state.base) {
            return Some(false);
        }
        let mut composed = state.base;
        if self.sampled.is_some() {
            let mut channels = state.channels;
            while channels != 0 {
                let start = (channels.trailing_zeros() * 4) as usize;
                let end = (start + 4).min(usize::from(payload.len));
                if start < end {
                    composed.bytes[start..end].copy_from_slice(&payload.bytes[start..end]);
                    composed.len = composed.len.max(end as u8);
                }
                channels &= channels - 1;
            }
        }
        Some(update(payload, composed))
    }
}

impl UiTree {
    pub(crate) fn apply_material_property(
        &mut self,
        id: NodeId,
        name: &str,
        value: &UiValue,
    ) -> Option<bool> {
        let param = MaterialParam::from_name(name)?;
        Some(
            param
                .authored_value(value)
                .is_some_and(|value| self.set_material_parameter(id, param, &value)),
        )
    }

    /// Updates a payload field and reports paint changes or a transition that was started.
    /// Authored fields also settle while a bound material handle is pending.
    pub fn set_material_parameter(
        &mut self,
        id: NodeId,
        param: MaterialParam,
        value: &UiValue,
    ) -> bool {
        let Some(sample) = param.sample(value) else {
            return false;
        };
        let property = MotionProperty::MaterialParam(param);
        let animated = self
            .motion
            .nodes
            .get(&id)
            .and_then(|node| node.player.as_ref())
            .is_some_and(|player| {
                player.sampled.is_some()
                    && player
                        .material
                        .as_ref()
                        .is_some_and(|material| material.channels & param.channel_mask() != 0)
            });
        let previous = self.read_material_sample(id, param);
        if !animated
            && matches!(self.kind(id), Some(NodeKind::Custom { .. }))
            && self.motion.retarget(id, property, previous, sample)
        {
            self.prepare_material_payload(id);
            return true;
        }
        self.write_underlying_material_sample(id, param, sample)
    }

    /// Updates the underlying raw payload while retaining a playing keyframe's visible channels.
    pub(crate) fn update_animated_material_payload(
        &mut self,
        id: NodeId,
        payload: Option<MaterialParameters>,
    ) -> bool {
        self.update_material_base(id, |base| update(base, payload.unwrap_or(EMPTY_PAYLOAD)))
            .is_some()
    }

    fn update_material_base(
        &mut self,
        id: NodeId,
        update_base: impl FnOnce(&mut MaterialParameters) -> bool,
    ) -> Option<bool> {
        let player = self.motion.nodes.get_mut(&id)?.player.as_mut()?;
        let changed =
            player.update_material_base(self.material_parameters.get_mut(id)?, update_base)?;
        Some(self.mark_material_payload_changed(id, changed))
    }

    pub(super) fn write_underlying_material_sample(
        &mut self,
        id: NodeId,
        param: MaterialParam,
        value: Sample,
    ) -> bool {
        match self.update_material_base(id, |base| param.write(base, value)) {
            Some(changed) => changed,
            None => self.write_material_sample(id, param, value),
        }
    }

    pub(super) fn apply_transition_sample(
        &mut self,
        id: NodeId,
        prop: MotionProperty,
        value: Sample,
        player: Option<&mut AnimationPlayer>,
    ) -> bool {
        if let MotionProperty::MaterialParam(param) = prop
            && let Some(changed) = player.and_then(|player| {
                player.update_material_base(self.material_parameters.get_mut(id)?, |base| {
                    param.write(base, value)
                })
            })
        {
            self.mark_material_payload_changed(id, changed)
        } else {
            self.apply_motion(id, prop, value, false)
        }
    }

    pub(super) fn read_material_sample(&self, id: NodeId, param: MaterialParam) -> Sample {
        self.material_parameters
            .get(id)
            .map_or([0.0; 4], |p| param.read(p))
    }

    pub(super) fn prepare_material_payload(&mut self, id: NodeId) {
        if self.material_parameters.get(id).is_none() {
            self.material_parameters.insert(id, EMPTY_PAYLOAD);
        }
    }

    pub(super) fn write_material_sample(
        &mut self,
        id: NodeId,
        param: MaterialParam,
        value: Sample,
    ) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        self.prepare_material_payload(id);
        let changed = param.write(&mut self.material_parameters[id], value);
        self.mark_material_payload_changed(id, changed)
    }

    pub(super) fn restore_material_payload(
        &mut self,
        id: NodeId,
        state: &MaterialPlayback,
    ) -> bool {
        let changed = update(&mut self.material_parameters[id], state.base);
        self.mark_material_payload_changed(id, changed)
    }

    fn mark_material_payload_changed(&mut self, id: NodeId, changed: bool) -> bool {
        let visible = changed && matches!(self.kind(id), Some(NodeKind::Custom { .. }));
        if visible {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        visible
    }
}
