use fret_core::UiValue;
use fret_data::{FieldKind, UiReflect, UiSchema, fret_schema};
use fret_render::Color;
use fret_widgets::primitives::TreeReparent;
use fret_widgets::{EditHistory, InspectTarget, InspectorEdit, TargetId};
use std::{borrow::Cow, sync::OnceLock};

pub(super) const GROUPS: usize = 1_000;
pub(super) const GROUP_SIZE: usize = 10;
pub(super) const SIZE: &str = "editor.object.size";
pub(super) const POSITION: &str = "editor.object.position";
pub(super) const TINT: &str = "editor.object.tint";
pub(super) const MESH: &str = "editor.preview.mesh";
pub(super) const SOURCE_MESH: &str = "editor.preview.source_mesh";
pub(super) const PREVIEW_OBJECT: TargetId = TargetId(10_000);

pub(super) enum DocumentEdit {
    Property(InspectorEdit),
    Reparent(TreeReparent),
}

impl From<InspectorEdit> for DocumentEdit {
    fn from(edit: InspectorEdit) -> Self {
        Self::Property(edit)
    }
}

pub(super) struct Document {
    pub targets: Targets,
    pub history: EditHistory<DocumentEdit>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            targets: Targets {
                objects: (0..GROUPS * GROUP_SIZE).map(SceneObject::new).collect(),
                preview: PreviewObject::default(),
            },
            history: EditHistory::default(),
        }
    }
}

pub(super) struct Targets {
    pub objects: Vec<SceneObject>,
    pub preview: PreviewObject,
}

impl InspectTarget for Targets {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        if id == PREVIEW_OBJECT {
            return Some(&self.preview);
        }
        let object = self.objects.get(usize::try_from(id.0).ok()?)?;
        object.alive.then_some(object)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        if id == PREVIEW_OBJECT {
            return Some(&mut self.preview);
        }
        let object = self.objects.get_mut(usize::try_from(id.0).ok()?)?;
        object.alive.then_some(object)
    }
}

pub(super) struct SceneObject {
    pub id: usize,
    pub position: [f32; 3],
    pub size: f64,
    pub visible: bool,
    pub tint: Color,
    pub tint_revision: u64,
    pub name: String,
    pub alive: bool,
}

impl SceneObject {
    pub fn new(id: usize) -> Self {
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
        let slot = id % GROUP_SIZE;
        Self {
            id,
            position: [0.0, if slot == 0 { 0.2 } else { 0.0 }, 0.0],
            size: if slot == 0 {
                1.4
            } else {
                0.55 + ((slot + id / GROUP_SIZE) % 5) as f64 * 0.09
            },
            visible: true,
            tint: if slot.is_multiple_of(2) {
                Color::from_srgb8(213, 73, 71, 255)
            } else {
                Color::from_srgb8(77, 125, 239, 255)
            },
            tint_revision: 0,
            name: if slot == 0 {
                format!("Sector {:04}", id / GROUP_SIZE + 1)
            } else {
                NAMES[slot - 1].to_owned()
            },
            alive: true,
        }
    }
}

impl UiReflect for SceneObject {
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        Cow::Borrowed(SCHEMA.get_or_init(|| {
            fret_schema!("Scene Object";
                "editor.object.name" => "Name", FieldKind::String, read_only = true;
                "editor.object.position" => "Position", FieldKind::Vec3 {
                    drag_speed: 0.012,
                }, category = "Transform";
                "editor.object.size" => "Size", FieldKind::Float {
                    min: Some(0.25), max: Some(2.0), drag_speed: 0.009,
                }, category = "Transform";
                "editor.object.visible" => "Visible", FieldKind::Bool, category = "Rendering";
                "editor.object.tint" => "Tint", FieldKind::Color, category = "Rendering";
            )
        }))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        Some(match path {
            "editor.object.name" => self.name.as_str().into(),
            POSITION => UiValue::Vec3(self.position),
            SIZE => UiValue::F64(self.size),
            "editor.object.visible" => UiValue::Bool(self.visible),
            TINT => UiValue::Color(self.tint),
            _ => return None,
        })
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        match (path, value) {
            (POSITION, UiValue::Vec3(value)) if value.iter().all(|axis| axis.is_finite()) => {
                self.position = value;
            }
            (SIZE, UiValue::F64(value)) if value.is_finite() => self.size = value.clamp(0.25, 2.0),
            ("editor.object.visible", UiValue::Bool(value)) => self.visible = value,
            (TINT, UiValue::Color(value)) => {
                self.tint = value;
                self.tint_revision += 1;
            }
            _ => return false,
        }
        true
    }
}

#[derive(Default)]
pub(super) struct PreviewObject {
    pub mesh: String,
    pub mesh_revision: u64,
}

impl UiReflect for PreviewObject {
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        Cow::Borrowed(SCHEMA.get_or_init(|| {
            fret_schema!("Preview";
                "editor.preview.mesh" => "Preview Mesh", FieldKind::Asset { types: vec!["Mesh".into()] };
                "editor.preview.source_mesh" => "Source Mesh", FieldKind::Asset { types: vec!["Mesh".into()] }, read_only = true;
            )
        }))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        match path {
            MESH => Some(self.mesh.as_str().into()),
            SOURCE_MESH => Some("Built-in".into()),
            _ => None,
        }
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        let Some(mesh) = value.as_str().filter(|_| path == MESH) else {
            return false;
        };
        self.mesh = mesh.to_owned();
        self.mesh_revision += 1;
        true
    }
}
