use std::collections::HashMap;

use fret_canvas::{BezierCurve, CurveSnapshot, GradientRamp, GradientSnapshot};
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

#[derive(Debug, PartialEq)]
pub(crate) enum WidgetSnapshot {
    Curve(CurveSnapshot),
    Gradient(GradientSnapshot),
}

impl InspectorController {
    /// Captures the curve and the selected fields before the first live update.
    pub fn begin_curve(
        &mut self,
        path: &str,
        curve: &mut BezierCurve,
    ) -> Result<bool, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Curve1D)?;
        Ok(self.begin_widget_edit(path, || {
            curve
                .begin_gesture()
                .then(|| WidgetSnapshot::Curve(curve.snapshot()))
        }))
    }

    /// Submits a gesture started by [`Self::begin_curve`]. Rejection keeps it available for retry or cancel.
    pub fn commit_curve(
        &mut self,
        path: &str,
        curve: &mut BezierCurve,
        encode: impl FnOnce(&BezierCurve) -> UiValue,
        sink: &mut dyn TransactionSink,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Curve1D)?;
        let edit =
            self.prepare_widget_edit(path, WidgetSnapshot::Curve(curve.snapshot()), || {
                encode(curve)
            })?;
        let receipt = edit.map(|edit| sink.apply(edit)).transpose()?;
        if self.finish_widget_edit(path, receipt.as_ref()) {
            if receipt.is_some() {
                curve.commit_gesture();
            } else {
                curve.cancel_gesture();
            }
        }
        Ok(receipt)
    }

    /// Cancels the curve gesture and discards its Inspector baseline.
    pub fn cancel_curve(&mut self, path: &str, curve: &mut BezierCurve) -> bool {
        self.finish_widget_edit(path, None);
        curve.cancel_gesture()
    }

    /// Captures the ramp and the selected fields before the first live update.
    pub fn begin_gradient(
        &mut self,
        path: &str,
        gradient: &mut GradientRamp,
    ) -> Result<bool, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Gradient)?;
        Ok(self.begin_widget_edit(path, || {
            gradient
                .begin_gesture()
                .then(|| WidgetSnapshot::Gradient(gradient.snapshot()))
        }))
    }

    /// Submits a gesture started by [`Self::begin_gradient`]. Rejection keeps it available for retry or cancel.
    pub fn commit_gradient(
        &mut self,
        path: &str,
        gradient: &mut GradientRamp,
        encode: impl FnOnce(&GradientRamp) -> UiValue,
        sink: &mut dyn TransactionSink,
    ) -> Result<Option<EditReceipt>, WriteRejection> {
        self.require_widget(path, FieldWidgetKind::Gradient)?;
        let edit =
            self.prepare_widget_edit(path, WidgetSnapshot::Gradient(gradient.snapshot()), || {
                encode(gradient)
            })?;
        let receipt = edit.map(|edit| sink.apply(edit)).transpose()?;
        if self.finish_widget_edit(path, receipt.as_ref()) {
            if receipt.is_some() {
                gradient.commit_gesture();
            } else {
                gradient.cancel_gesture();
            }
        }
        Ok(receipt)
    }

    /// Cancels the ramp gesture and discards its Inspector baseline.
    pub fn cancel_gradient(&mut self, path: &str, gradient: &mut GradientRamp) -> bool {
        self.finish_widget_edit(path, None);
        gradient.cancel_gesture()
    }
}
