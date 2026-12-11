use std::borrow::Cow;

use fret_data::{FieldKind, UiReflect, UiSchema, UiValue, fret_schema};
use fret_inspector::{
    DocumentId, InspectorController, InspectorTargets, ModelInspectorParts, TargetRef,
};
use fret_render::Color;
use fret_test::FretTester;

pub const SCENE: &str = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { InspectorColorEdit, InspectorEditRequest, PropertyInspector } from "@fret_ui/studio/components/workbench_inspector.fret"

action edit(InspectorEditRequest)

action edit_color(InspectorColorEdit)

action reset(String) = "reset_override"

export component Scene() {
    col(w: 100%, h: 100%, pad: 16px, bg: $StudioTokens.surface.base) {
        PropertyInspector(
            model: { document: 1u64, targets: [0u64, 1u64] },
            w: 380px,
            h: 252px,
        ) {
            on edit(value) => emit edit(value)
            on color_edit(value) => emit edit_color(value)
            on revert_override(path) => emit reset(path)
        }
    }
}
"#;

pub const INHERITED: Color = Color::from_linear(0.02, 0.3, 0.52, 1.0);
pub const OVERRIDE: Color = Color::from_linear(0.75, 0.18, 0.06, 1.0);

pub struct Tint {
    pub override_color: Option<Color>,
    pub rim: Color,
}

impl UiReflect for Tint {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Surface";
            "tint" => "Tint", FieldKind::Color;
            "rim" => "Rim", FieldKind::Rgb;
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        match path {
            "tint" => Some(self.override_color.unwrap_or(INHERITED).into()),
            "rim" => Some(self.rim.into()),
            _ => None,
        }
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if path == "rim"
            && let Some(color) = value.as_color()
        {
            self.rim = color;
            return true;
        }
        false
    }

    fn field_override(&self, path: &str) -> Option<Option<UiValue>> {
        (path == "tint").then(|| self.override_color.map(Into::into))
    }

    fn set_field_override(&mut self, path: &str, value: Option<UiValue>) -> bool {
        if path != "tint" {
            return false;
        }
        self.override_color = value.and_then(|value| value.as_color());
        true
    }
}

pub struct TintTargets(pub [Tint; 2]);

impl TintTargets {
    pub fn new() -> Self {
        Self([
            Tint {
                override_color: Some(OVERRIDE),
                rim: OVERRIDE,
            },
            Tint {
                override_color: None,
                rim: OVERRIDE,
            },
        ])
    }
}

impl InspectorTargets for TintTargets {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        (target.document == DocumentId(1)).then_some(())?;
        self.0
            .get(usize::try_from(target.target.0).ok()?)
            .map(|tint| tint as &dyn UiReflect)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        (target.document == DocumentId(1)).then_some(())?;
        self.0
            .get_mut(usize::try_from(target.target.0).ok()?)
            .map(|tint| tint as &mut dyn UiReflect)
    }
}

pub fn publish(
    ui: &mut FretTester,
    controller: &mut InspectorController,
    targets: &TintTargets,
) -> ModelInspectorParts {
    let root = ui
        .tree
        .find_by_key(ui.root(), "property-inspector")
        .unwrap();
    ui.with_mount(|tree, store, _, mount| {
        let mut parts = ModelInspectorParts::attach(tree, store, mount, root).unwrap();
        parts
            .publish(controller, targets, tree, store, mount)
            .unwrap();
        parts
    })
    .unwrap()
}
