use fret_core::{PathId, UiValue};
use fret_data::{FieldKind, UiReflect, UiSchema, fret_schema};
use std::{borrow::Cow, sync::OnceLock};

pub(super) const GROUPS: usize = 1_000;
pub(super) const GROUP_SIZE: usize = 10;
pub(super) const SIZE: &str = "editor.object.size";

pub(super) struct SceneObject {
    pub id: usize,
    pub elevation: f64,
    pub size: f64,
    pub visible: bool,
}

impl SceneObject {
    pub fn new(id: usize) -> Self {
        let slot = id % GROUP_SIZE;
        Self {
            id,
            elevation: if slot == 0 { 0.2 } else { 0.0 },
            size: if slot == 0 {
                1.4
            } else {
                0.55 + ((slot + id / GROUP_SIZE) % 5) as f64 * 0.09
            },
            visible: true,
        }
    }

    pub fn name(&self) -> String {
        const NAMES: [&str; GROUP_SIZE - 1] = [
            "Relay",
            "Sensor",
            "Power Cell",
            "Beacon",
            "Habitat",
            "Terminal",
            "Antenna",
            "Service Module",
            "Probe",
        ];
        let slot = self.id % GROUP_SIZE;
        if slot == 0 {
            format!("Sector {:04}", self.id / GROUP_SIZE + 1)
        } else {
            NAMES[slot - 1].to_owned()
        }
    }
}

impl UiReflect for SceneObject {
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        Cow::Borrowed(SCHEMA.get_or_init(|| {
            fret_schema!("Scene Object";
                "editor.object.name" => "Name", FieldKind::String, read_only = true;
                "editor.object.elevation" => "Elevation", FieldKind::Float {
                    min: Some(0.0), max: Some(3.0), drag_speed: 0.012,
                }, category = "Transform";
                "editor.object.size" => "Size", FieldKind::Float {
                    min: Some(0.25), max: Some(2.0), drag_speed: 0.009,
                }, category = "Transform";
                "editor.object.visible" => "Visible", FieldKind::Bool, category = "Rendering";
            )
        }))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        Some(match path {
            "editor.object.name" => UiValue::Str(self.name().into()),
            "editor.object.elevation" => UiValue::F64(self.elevation),
            SIZE => UiValue::F64(self.size),
            "editor.object.visible" => UiValue::Bool(self.visible),
            _ => return None,
        })
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        match (path, value) {
            ("editor.object.elevation", UiValue::F64(value)) if value.is_finite() => {
                self.elevation = value.clamp(0.0, 3.0);
            }
            (SIZE, UiValue::F64(value)) if value.is_finite() => self.size = value.clamp(0.25, 2.0),
            ("editor.object.visible", UiValue::Bool(value)) => self.visible = value,
            _ => return false,
        }
        true
    }
}

pub(super) struct Undo {
    pub object: usize,
    pub path: PathId,
    pub before: UiValue,
}
