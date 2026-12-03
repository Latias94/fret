use std::collections::BTreeMap;

use fret_data::{FieldKind, UiValue};
use fret_render::Color;
use smol_str::SmolStr;

use crate::{WriteRejection, transaction::rejection};

/// Stable for the life of a map row or an uncommitted insertion, including across renames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DraftId(pub u64);

#[derive(Debug)]
pub struct MapKeyDraft {
    pub id: DraftId,
    pub path: SmolStr,
    pub original: Option<SmolStr>,
    pub text: SmolStr,
    pub issue: Option<WriteRejection>,
    pub(crate) editing: bool,
}

#[derive(Debug, Default)]
pub(crate) struct MapDrafts {
    pub(crate) rows: BTreeMap<DraftId, MapKeyDraft>,
    next_id: u64,
}

impl MapDrafts {
    pub(crate) fn add(&mut self, path: &str, key: Option<SmolStr>) -> DraftId {
        let id = DraftId(self.next_id);
        self.next_id += 1;
        self.rows.insert(
            id,
            MapKeyDraft {
                id,
                path: path.into(),
                text: key.clone().unwrap_or_default(),
                editing: key.is_none(),
                original: key,
                issue: None,
            },
        );
        id
    }
}

/// The structural controls operated on one reflected list field.
#[derive(Debug, Clone, PartialEq)]
pub enum ListEdit {
    Add(UiValue),
    AddDefault,
    Remove(usize),
    Move { from: usize, to: usize },
}

pub(crate) fn payload_kind(mut kind: &FieldKind) -> &FieldKind {
    while let FieldKind::Optional(inner) = kind {
        kind = inner;
    }
    kind
}

pub(crate) fn map_key(kind: &FieldKind, text: &str) -> Result<SmolStr, WriteRejection> {
    let result = match payload_kind(kind) {
        FieldKind::Int { min, max } => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|value| {
                min.is_none_or(|min| *value >= min) && max.is_none_or(|max| *value <= max)
            })
            .map(|key| key.to_string().into()),
        FieldKind::Bool => text
            .trim()
            .parse::<bool>()
            .ok()
            .map(|key| key.to_string().into()),
        FieldKind::String | FieldKind::Asset { .. } => Some(text.into()),
        FieldKind::Enum(choices) => choices.iter().find(|key| *key == text).cloned(),
        _ => None,
    };
    result.ok_or_else(|| {
        rejection(
            "map.key_type",
            "The map key does not match its declared type",
        )
    })
}

pub(crate) fn initial_value(kind: &FieldKind) -> Option<UiValue> {
    Some(match kind {
        FieldKind::Optional(_) => UiValue::Null,
        FieldKind::Bool => false.into(),
        FieldKind::Int { min, max } => 0_i64
            .max(min.unwrap_or(i64::MIN))
            .min(max.unwrap_or(i64::MAX))
            .into(),
        FieldKind::Float { min, max, .. } => 0_f64
            .max(min.unwrap_or(f64::NEG_INFINITY))
            .min(max.unwrap_or(f64::INFINITY))
            .into(),
        FieldKind::String | FieldKind::Asset { .. } => "".into(),
        FieldKind::Enum(choices) => choices.first()?.as_str().into(),
        FieldKind::Vec2 { .. } => UiValue::Vec2([0.0; 2]),
        FieldKind::Vec3 { .. } => UiValue::Vec3([0.0; 3]),
        FieldKind::Vec4 { .. } => UiValue::Vec4([0.0; 4]),
        FieldKind::Color | FieldKind::Rgb => UiValue::Color(Color::TRANSPARENT),
        FieldKind::List(_) => UiValue::List(Default::default()),
        FieldKind::Map { .. } => UiValue::Object(Default::default()),
        FieldKind::Record(schema) => UiValue::Object(
            schema
                .fields
                .iter()
                .map(|meta| Some((meta.path.clone(), initial_value(&meta.kind)?)))
                .collect::<Option<BTreeMap<_, _>>>()?
                .into(),
        ),
        _ => return None,
    })
}
