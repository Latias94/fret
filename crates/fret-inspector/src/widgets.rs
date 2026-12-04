use std::collections::HashMap;

use fret_canvas::{BezierCurve, GradientRamp};
use fret_data::{FieldKind, UiValue};
use smol_str::SmolStr;

use crate::{EditReceipt, InspectorController, SchemaId, TransactionSink, WriteRejection};

/// The discriminant of a reflection kind, independent of ranges, units, and payload schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FieldKindId {
    Bool,
    Int,
    Float,
    String,
    Enum,
    Vec2,
    Vec3,
    Vec4,
    Color,
    Rgb,
    Asset,
    Optional,
    List,
    Map,
    Record,
    Other,
}

impl FieldKindId {
    pub fn of(kind: &FieldKind) -> Self {
        match kind {
            FieldKind::Bool => Self::Bool,
            FieldKind::Int { .. } | FieldKind::UInt { .. } => Self::Int,
            FieldKind::Float { .. } => Self::Float,
            FieldKind::String => Self::String,
            FieldKind::Enum(_) => Self::Enum,
            FieldKind::Vec2 { .. } => Self::Vec2,
            FieldKind::Vec3 { .. } => Self::Vec3,
            FieldKind::Vec4 { .. } => Self::Vec4,
            FieldKind::Color => Self::Color,
            FieldKind::Rgb => Self::Rgb,
            FieldKind::Asset { .. } => Self::Asset,
            FieldKind::Optional(_) => Self::Optional,
            FieldKind::List(_) => Self::List,
            FieldKind::Map { .. } => Self::Map,
            FieldKind::Record(_) => Self::Record,
            _ => Self::Other,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::String => "string",
            Self::Enum => "enum",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Vec4 => "vec4",
            Self::Color => "color",
            Self::Rgb => "rgb",
            Self::Asset => "asset",
            Self::Optional => "optional",
            Self::List => "list",
            Self::Map => "map",
            Self::Record => "record",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldWidgetKind {
    Angle,
    LayerMask,
    Curve1D,
    Gradient,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldWidget {
    /// Identifier projected into the skin's `widget` field.
    pub part: SmolStr,
    pub kind: FieldWidgetKind,
}

#[derive(Debug, Default)]
pub struct FieldWidgetRegistry {
    kinds: HashMap<FieldKindId, FieldWidget>,
    tags: HashMap<SmolStr, FieldWidget>,
    fields: HashMap<SchemaId, HashMap<SmolStr, SmolStr>>,
}

impl FieldWidgetRegistry {
    pub fn register_kind(&mut self, kind: FieldKindId, widget: FieldWidget) -> Option<FieldWidget> {
        self.kinds.insert(kind, widget)
    }

    pub fn register_tag(
        &mut self,
        tag: impl Into<SmolStr>,
        widget: FieldWidget,
    ) -> Option<FieldWidget> {
        self.tags.insert(tag.into(), widget)
    }

    pub fn tag_field(
        &mut self,
        schema: SchemaId,
        field: impl Into<SmolStr>,
        tag: impl Into<SmolStr>,
    ) {
        self.fields
            .entry(schema)
            .or_default()
            .insert(field.into(), tag.into());
    }

    pub fn resolve(
        &self,
        schema: &SchemaId,
        field: &str,
        kind: &FieldKind,
    ) -> Option<&FieldWidget> {
        self.fields
            .get(schema)
            .and_then(|fields| fields.get(field))
            .and_then(|tag| self.tags.get(tag))
            .or_else(|| self.kinds.get(&FieldKindId::of(kind)))
    }
}

impl InspectorController {
    /// Converts one complete canvas gesture through the host's reflected value representation.
    pub fn commit_curve(
        &mut self,
        path: &str,
        curve: &mut BezierCurve,
        encode: impl FnOnce(&BezierCurve) -> UiValue,
        sink: &mut dyn TransactionSink,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Curve1D)?;
        curve
            .commit_gesture()
            .map(|_| self.write_field(path, None, encode(curve), sink))
            .transpose()
    }

    /// Routes one ramp gesture through the same transaction path as a numeric or text edit.
    pub fn commit_gradient(
        &mut self,
        path: &str,
        gradient: &mut GradientRamp,
        encode: impl FnOnce(&GradientRamp) -> UiValue,
        sink: &mut dyn TransactionSink,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Gradient)?;
        gradient
            .commit_gesture()
            .map(|_| self.write_field(path, None, encode(gradient), sink))
            .transpose()
    }
}
