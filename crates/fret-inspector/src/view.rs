use std::{borrow::Cow, collections::BTreeSet};

use fret_core::{EditMode, value::VectorChannel};
use fret_data::{FieldKind, FieldMeta, UiReflect, UiSchema, UiValue, reflect::KeyframeAddress};
use smol_str::SmolStr;

use crate::{DraftId, FieldWidget, TargetRef, WriteRejection, collections::payload_kind};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaId(pub SmolStr);

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(pub SmolStr);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasonId(pub SmolStr);

/// Agreement over every selected target. Uniform null is represented by `SameNull`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consensus<T> {
    Same(T),
    SameNull,
    Mixed,
    Unavailable(ReasonId),
}

impl<T: PartialEq> Consensus<T> {
    pub fn agree(values: impl IntoIterator<Item = Result<T, ReasonId>>) -> Self {
        let mut values = values.into_iter();
        let first = match values.next() {
            Some(Ok(value)) => value,
            Some(Err(reason)) => return Self::Unavailable(reason),
            None => return Self::Unavailable(ReasonId("selection.empty".into())),
        };
        let mut mixed = false;
        for value in values {
            match value {
                Ok(value) => mixed |= value != first,
                Err(reason) => return Self::Unavailable(reason),
            }
        }
        if mixed {
            Self::Mixed
        } else {
            Self::Same(first)
        }
    }
}

impl Consensus<UiValue> {
    fn reflect(values: impl IntoIterator<Item = Result<UiValue, ReasonId>>) -> Self {
        match Self::agree(values) {
            Self::Same(UiValue::Null) => Self::SameNull,
            consensus => consensus,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyframeMark {
    Unsupported,
    Unanimated,
    AnimatedUnkeyed,
    KeyedAtPlayhead,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverrideState {
    Unsupported,
    Inherited,
    Overridden,
}

/// Persist this value with the pane's settings. Group identity comes from `FieldMeta::category`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SectionFolds(BTreeSet<(SchemaId, GroupId)>);

impl SectionFolds {
    pub fn is_folded(&self, schema: &SchemaId, group: &GroupId) -> bool {
        self.0.contains(&(schema.clone(), group.clone()))
    }

    pub fn set(&mut self, schema: SchemaId, group: GroupId, folded: bool) {
        if folded {
            self.0.insert((schema, group));
        } else {
            self.0.remove(&(schema, group));
        }
    }

    pub fn folded(&self) -> impl Iterator<Item = (&SchemaId, &GroupId)> {
        self.0.iter().map(|(schema, group)| (schema, group))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDraft {
    pub mode: EditMode,
    pub issue: Option<WriteRejection>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelView {
    pub channel: VectorChannel,
    pub label: &'static str,
    pub value: Consensus<UiValue>,
    pub draft: Option<FieldDraft>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldView {
    pub meta: FieldMeta,
    pub value: Consensus<UiValue>,
    pub channels: Vec<ChannelView>,
    pub presence: Option<Consensus<bool>>,
    pub keyframe: Consensus<KeyframeMark>,
    pub override_state: Consensus<OverrideState>,
    pub read_only: bool,
    pub read_only_reason: Option<SmolStr>,
    pub driven: bool,
    pub favorite: bool,
    pub draft: Option<FieldDraft>,
    pub widget: Option<FieldWidget>,
    pub children: Vec<FieldView>,
    pub map_key: Option<DraftId>,
    pub list_index: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SectionView {
    pub id: GroupId,
    pub expanded: bool,
    pub fields: Vec<FieldView>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InspectorView {
    pub schema: Option<SchemaId>,
    pub filter: SmolStr,
    /// Matching fields in host preference order, independent of section folds.
    pub favorites: Vec<FieldView>,
    pub sections: Vec<SectionView>,
}

impl InspectorView {
    pub fn favorites(&self) -> &[FieldView] {
        &self.favorites
    }
}

pub(crate) struct ReadTarget<'a> {
    pub(crate) id: TargetRef,
    pub(crate) object: Option<&'a dyn UiReflect>,
    pub(crate) schema: Option<Cow<'static, UiSchema>>,
}

#[derive(Debug)]
pub(crate) struct Sample {
    pub(crate) id: TargetRef,
    pub(crate) value: Result<UiValue, ReasonId>,
    pub(crate) local_override: Option<Option<UiValue>>,
    pub(crate) keyframe: Option<(KeyframeAddress, Option<UiValue>)>,
    pub(crate) animated: bool,
    pub(crate) read_only: Option<SmolStr>,
}

impl ReadTarget<'_> {
    pub(crate) fn read(&self, meta: &FieldMeta) -> Sample {
        let mut sample = Sample {
            id: self.id,
            value: Err(ReasonId("target.unavailable".into())),
            local_override: None,
            keyframe: None,
            animated: false,
            read_only: None,
        };
        let Some(object) = self.object else {
            return sample;
        };
        let path = meta.path.as_str();
        let Some(target_kind) = self
            .schema
            .as_ref()
            .and_then(|schema| schema.field_kind(path))
            .filter(|target_kind| crate::inspector::kinds_compatible(target_kind, &meta.kind))
        else {
            sample.value = Err(ReasonId("field.incompatible".into()));
            return sample;
        };
        sample.value = match object.get_field(path) {
            Some(value) if target_kind.accepts_value(&value) => Ok(value),
            Some(_) => Err(ReasonId("field.incompatible".into())),
            None => Err(ReasonId("field.unavailable".into())),
        };
        sample.local_override = object.field_override(path);
        sample.keyframe = object.field_keyframe_address(path).and_then(|address| {
            object
                .field_keyframe_at(path, address)
                .map(|value| (address, value))
        });
        sample.animated =
            matches!(sample.keyframe, Some((_, None))) && object.field_is_animated(path);
        sample.read_only = object.read_only_reason(path);
        sample
    }
}

#[derive(Debug)]
pub(crate) struct FieldSnapshot {
    pub(crate) meta: FieldMeta,
    pub(crate) samples: Vec<Sample>,
    pub(crate) children: Vec<SmolStr>,
    pub(crate) map_key: Option<DraftId>,
    pub(crate) list_index: Option<usize>,
}

impl FieldSnapshot {
    pub(crate) fn read_only(&self) -> bool {
        self.meta.read_only
            || self
                .samples
                .iter()
                .any(|sample| sample.value.is_err() || sample.read_only.is_some())
    }

    pub(crate) fn view(
        &self,
        widget: Option<&FieldWidget>,
        driven: bool,
        favorite: bool,
        draft: impl Fn(Option<VectorChannel>) -> Option<FieldDraft>,
        children: Vec<FieldView>,
    ) -> FieldView {
        FieldView {
            meta: self.meta.clone(),
            read_only: driven || self.read_only(),
            driven,
            favorite,
            read_only_reason: self
                .samples
                .iter()
                .find_map(|sample| sample.read_only.clone()),
            value: Consensus::reflect(self.samples.iter().map(|sample| sample.value.clone())),
            channels: payload_kind(&self.meta.kind)
                .channels()
                .iter()
                .map(|meta| ChannelView {
                    channel: meta.channel,
                    label: meta.label,
                    value: Consensus::reflect(self.samples.iter().map(|sample| {
                        let value = sample.value.as_ref().map_err(Clone::clone)?;
                        if *value == UiValue::Null {
                            Ok(UiValue::Null)
                        } else {
                            component(value, meta.channel)
                                .ok_or_else(|| ReasonId("channel.unavailable".into()))
                        }
                    })),
                    draft: draft(Some(meta.channel)),
                })
                .collect(),
            presence: matches!(self.meta.kind, FieldKind::Optional(_))
                .then(|| self.consensus(|value| *value != UiValue::Null)),
            keyframe: Consensus::agree(self.samples.iter().map(|sample| {
                sample.value.as_ref().map_err(Clone::clone)?;
                Ok(match sample.keyframe {
                    None => KeyframeMark::Unsupported,
                    Some((_, Some(_))) => KeyframeMark::KeyedAtPlayhead,
                    Some((_, None)) if sample.animated => KeyframeMark::AnimatedUnkeyed,
                    Some((_, None)) => KeyframeMark::Unanimated,
                })
            })),
            override_state: Consensus::agree(self.samples.iter().map(|sample| {
                sample.value.as_ref().map_err(Clone::clone)?;
                Ok(match sample.local_override {
                    None => OverrideState::Unsupported,
                    Some(None) => OverrideState::Inherited,
                    Some(Some(_)) => OverrideState::Overridden,
                })
            })),
            draft: draft(None),
            widget: widget.cloned(),
            children,
            map_key: self.map_key,
            list_index: self.list_index,
        }
    }

    fn consensus<T: PartialEq>(&self, project: impl Fn(&UiValue) -> T) -> Consensus<T> {
        Consensus::agree(
            self.samples
                .iter()
                .map(|sample| sample.value.as_ref().map(&project).map_err(Clone::clone)),
        )
    }
}

pub(crate) fn component(value: &UiValue, channel: VectorChannel) -> Option<UiValue> {
    match value {
        UiValue::Color(color) => {
            let scalar = color.to_array()[channel.index()];
            scalar.is_finite().then(|| UiValue::F64(f64::from(scalar)))
        }
        _ => channel.project(value),
    }
}
