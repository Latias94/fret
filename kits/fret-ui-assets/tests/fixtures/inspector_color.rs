use std::borrow::Cow;
use std::collections::BTreeMap;

use fret_data::{DataStore, FieldKind, UiReflect, UiSchema, UiValue, fret_schema};
use fret_inspector::{
    DocumentId, InspectorController, InspectorTargets, ModelInspectorParts, TargetRef,
};
use fret_render::Color;
use fret_test::FretTester;

const MODEL_TYPES: &str =
    include_str!("../../../../crates/fret-inspector/tests/fixtures/inspector_model.fret");

pub fn scene() -> String {
    format!(
        r#"@fret(1)

import {{ StudioTokens }} from "@fret_ui/studio/themes/dark.fret"

import {{ InspectorColorEdit, InspectorEditRequest as StudioEditRequest, InspectorModel as StudioModel, PropertyInspector }} from "@fret_ui/studio/components/workbench_inspector.fret"

{model_types}

extern readonly selection: InspectorModel

extern readonly rows: List<InspectorRow>

extern readonly projection: StudioModel

action edit(StudioEditRequest)

action edit_color(InspectorColorEdit)

action reset(String) = "reset_override"

export component Scene() {{
    col(w: 100%, h: 100%, pad: 16px, bg: $StudioTokens.surface.base) {{
        reflection_inspector &inspector_host(model: selection, rows: rows, studio_model: projection) {{
            PropertyInspector(
                model: projection,
                w: 380px,
                h: 252px,
                key: "property-inspector",
            ) {{
                on edit(value) => emit edit(value)
                on color_edit(value) => emit edit_color(value)
                on revert_override(path) => emit reset(path)
            }}
        }}
    }}
}}
"#,
        model_types = MODEL_TYPES.strip_prefix("@fret(1)").unwrap(),
    )
}

pub fn initial_store() -> DataStore {
    let mut store = DataStore::new();
    let targets = UiValue::from(vec![0u64.into(), 1u64.into()]);
    let selection = store.path("selection");
    let rows = store.path("rows");
    let projection = store.path("projection");
    let mut sel_map = BTreeMap::new();
    sel_map.insert("document".into(), 1u64.into());
    sel_map.insert("targets".into(), targets.clone());
    assert!(store.set(selection, UiValue::Object(sel_map.into())));
    assert!(store.set(rows, UiValue::List(Vec::new().into())));
    let mut proj_map = BTreeMap::new();
    proj_map.insert("document".into(), 1u64.into());
    proj_map.insert("targets".into(), targets);
    proj_map.insert("groups".into(), UiValue::List(Vec::new().into()));
    assert!(store.set(projection, UiValue::Object(proj_map.into())));
    store
}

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
    let host = ui.mounted().unwrap().named_node("inspector_host").unwrap();
    ui.with_mount(|tree, store, _, mount| {
        let mut parts = ModelInspectorParts::attach(tree, store, mount, host).unwrap();
        parts
            .publish(controller, targets, tree, store, mount)
            .unwrap();
        parts
    })
    .unwrap()
}
