use fret_core::UiValue;
use fret_data::{
    FieldKind, UiReflect, UiSchema, fret_schema,
    reflect::{KeyframeAddress, SmolStr, map_entry_path},
};
use fret_inspector::{
    DocumentEdit as PropertyEdit, DocumentEditSink, DocumentId, EditReceipt, EditValue,
    InspectorTargets, ReflectedSink, SectionFolds, TargetEdit, TargetId, TargetRef,
    TransactionSink, WriteRejection,
};
use fret_inspector::{EditHistory, MergeMode};
use fret_render::Color;

use super::lists::TreeReparent;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

use super::{HistoryDirection, Result};

pub(super) const GROUPS: usize = 1_000;
pub(super) const GROUP_SIZE: usize = 10;
pub(super) const DOCUMENT: DocumentId = DocumentId(1);
pub(super) const SIZE: &str = "editor.object.size";
pub(super) const POSITION: &str = "editor.object.position";
pub(super) const OFFSET: &str = "editor.object.offset";
pub(super) const ROTATION: &str = "editor.object.rotation";
pub(super) const TINT: &str = "editor.object.tint";
pub(super) const NOTE: &str = "editor.object.note";
pub(super) const LOD_DISTANCES: &str = "editor.object.lod_distances";
pub(super) const METADATA: &str = "editor.object.metadata";
pub(super) const DRAW_DIAMETER: &str = "editor.object.draw_diameter";
pub(super) const MESH: &str = "editor.preview.mesh";
pub(super) const SOURCE_MESH: &str = "editor.preview.source_mesh";
pub(super) const PREVIEW_OBJECT: TargetId = TargetId(10_000);

const NAME: &str = "editor.object.name";
const VISIBLE: &str = "editor.object.visible";
pub(super) const SCENE_SCHEMA: &str = "Scene Object";
const SIZE_LIMITS: [f64; 2] = [0.25, 2.0];
pub(super) const SIZE_SOFT_LIMITS: [f64; 2] = [0.4, 1.85];
const PLAYHEAD: KeyframeAddress = KeyframeAddress(0);

pub(super) enum DocumentEdit {
    Property(PropertyEdit),
    Reparent(TreeReparent),
}

pub(super) struct Document {
    pub targets: Targets,
    pub history: EditHistory<DocumentEdit>,
    pub inspector_folds: SectionFolds,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            targets: Targets {
                objects: (0..GROUPS * GROUP_SIZE).map(SceneObject::new).collect(),
                preview: PreviewObject::default(),
            },
            history: EditHistory::default(),
            inspector_folds: SectionFolds::default(),
        }
    }
}

impl Document {
    pub fn edit<T>(&mut self, apply: impl FnOnce(&mut DocumentEditSink<'_>) -> T) -> T {
        apply(&mut RecordingSink {
            targets: ReflectedSink(&mut self.targets),
            history: &mut self.history,
        })
    }

    pub fn toggle_visibility(&mut self, index: usize) -> Result<bool> {
        let Some(object) = self
            .targets
            .objects
            .get(index)
            .filter(|object| object.alive)
        else {
            return Ok(false);
        };
        let visible = object.visible;
        let change = TargetEdit {
            target: TargetRef {
                document: DOCUMENT,
                target: TargetId(object.id as u64),
            },
            before: EditValue::Field(visible.into()),
            after: EditValue::Field((!visible).into()),
        };
        self.edit(|sink| {
            sink.apply(PropertyEdit {
                label: "Toggle visibility".into(),
                path: VISIBLE.into(),
                changes: vec![change],
            })
        })
        .map_err(|issue| issue.message.to_string())?;
        Ok(true)
    }

    pub fn replay(
        &mut self,
        direction: HistoryDirection,
        reparent: impl FnOnce(&TreeReparent) -> Result<()>,
    ) -> Result<bool> {
        let Self {
            targets, history, ..
        } = self;
        let apply = |edits: &[DocumentEdit]| match edits {
            [DocumentEdit::Reparent(edit)] => reparent(edit),
            [DocumentEdit::Property(edit)] => {
                let replay = match direction {
                    HistoryDirection::Undo => edit.reversed(),
                    HistoryDirection::Redo => edit.clone(),
                };
                ReflectedSink(targets)
                    .apply(replay)
                    .map_err(|issue| issue.message.to_string())?;
                Ok(())
            }
            _ => Err("Invalid editor history entry".into()),
        };
        match direction {
            HistoryDirection::Undo => history.try_undo(apply),
            HistoryDirection::Redo => history.try_redo(apply),
        }
    }
}

struct RecordingSink<'a> {
    targets: ReflectedSink<'a>,
    history: &'a mut EditHistory<DocumentEdit>,
}

impl TransactionSink<PropertyEdit> for RecordingSink<'_> {
    type Receipt = EditReceipt;
    type Rejection = WriteRejection;

    fn apply(&mut self, edit: PropertyEdit) -> std::result::Result<EditReceipt, WriteRejection> {
        let receipt = self.targets.apply(edit)?;
        if !receipt.applied.changes.is_empty() {
            self.history.push_with(
                receipt.applied.label.clone(),
                [DocumentEdit::Property(receipt.applied.clone())],
                MergeMode::Disable,
                true,
            );
        }
        Ok(receipt)
    }
}

pub(super) struct Targets {
    pub objects: Vec<SceneObject>,
    pub preview: PreviewObject,
}

impl InspectorTargets for Targets {
    fn resolve(&self, id: TargetRef) -> Option<&dyn UiReflect> {
        if id.document != DOCUMENT {
            return None;
        }
        if id.target == PREVIEW_OBJECT {
            return Some(&self.preview);
        }
        let object = self.objects.get(usize::try_from(id.target.0).ok()?)?;
        object.alive.then_some(object)
    }

    fn resolve_mut(&mut self, id: TargetRef) -> Option<&mut dyn UiReflect> {
        if id.document != DOCUMENT {
            return None;
        }
        if id.target == PREVIEW_OBJECT {
            return Some(&mut self.preview);
        }
        let object = self.objects.get_mut(usize::try_from(id.target.0).ok()?)?;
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
    offset: [f32; 2],
    rotation: [f32; 4],
    prefab_size: f64,
    size_override: Option<f64>,
    keyframes: BTreeMap<(&'static str, u64), UiValue>,
    note: UiValue,
    lod_distances: Arc<[UiValue]>,
    metadata: Arc<BTreeMap<SmolStr, UiValue>>,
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
        static LOD_DEFAULTS: OnceLock<Arc<[UiValue]>> = OnceLock::new();
        static METADATA_DEFAULTS: OnceLock<Arc<BTreeMap<SmolStr, UiValue>>> = OnceLock::new();
        let slot = id % GROUP_SIZE;
        let size = if slot == 0 {
            1.4
        } else {
            0.55 + ((slot + id / GROUP_SIZE) % 5) as f64 * 0.09
        };
        let rotation = [0.0, 0.0, 0.0, 1.0];
        let position = [0.0, if slot == 0 { 0.2 } else { 0.0 }, 0.0];
        let mut keyframes = BTreeMap::new();
        if id == 0 {
            keyframes.insert((POSITION, 24), UiValue::Vec3(position));
            keyframes.insert((ROTATION, PLAYHEAD.0), UiValue::Vec4(rotation));
        }
        Self {
            id,
            position,
            size,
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
            offset: [0.0; 2],
            rotation,
            prefab_size: if slot == 0 { 1.25 } else { size },
            size_override: (slot == 0).then_some(size),
            keyframes,
            note: UiValue::Null,
            lod_distances: Arc::clone(
                LOD_DEFAULTS.get_or_init(|| [12.0.into(), 32.0.into()].into()),
            ),
            metadata: Arc::clone(
                METADATA_DEFAULTS.get_or_init(|| {
                    Arc::new(BTreeMap::from([("variant".into(), "Default".into())]))
                }),
            ),
        }
    }
}

impl UiReflect for SceneObject {
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        Cow::Borrowed(SCHEMA.get_or_init(|| {
            fret_schema!(SCENE_SCHEMA;
                "editor.object.name" => "Name", FieldKind::String, category = "Object", read_only = true;
                "editor.object.note" => "Note", FieldKind::Optional(Box::new(FieldKind::String)), category = "Object";
                "editor.object.position" => "Position", FieldKind::Vec3 {
                    drag_speed: 0.012,
                }, category = "Transform";
                "editor.object.rotation" => "Rotation", FieldKind::Vec4 {
                    drag_speed: 0.01,
                }, category = "Transform";
                "editor.object.size" => "Size", FieldKind::Float {
                    min: Some(SIZE_LIMITS[0]), max: Some(SIZE_LIMITS[1]), drag_speed: 0.009,
                }, category = "Transform";
                "editor.object.draw_diameter" => "Diameter", FieldKind::Float {
                    min: None, max: None, drag_speed: 0.01,
                }, category = "Transform", read_only = true;
                "editor.object.visible" => "Visible", FieldKind::Bool, category = "Rendering";
                "editor.object.tint" => "Tint", FieldKind::Color, category = "Rendering";
                "editor.object.offset" => "UV offset", FieldKind::Vec2 {
                    drag_speed: 0.01,
                }, category = "Rendering";
                "editor.object.lod_distances" => "LOD distances", FieldKind::List(Box::new(FieldKind::Float {
                    min: Some(0.0), max: None, drag_speed: 0.1,
                })), category = "Data";
                "editor.object.metadata" => "Metadata", FieldKind::Map {
                    key: Box::new(FieldKind::String), value: Box::new(FieldKind::String),
                }, category = "Data";
            )
        }))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        Some(match path {
            NAME => self.name.as_str().into(),
            NOTE => self.note.clone(),
            POSITION => UiValue::Vec3(self.position),
            ROTATION => UiValue::Vec4(self.rotation),
            OFFSET => UiValue::Vec2(self.offset),
            SIZE => UiValue::F64(self.size),
            DRAW_DIAMETER => UiValue::F64(self.size * 2.0),
            VISIBLE => UiValue::Bool(self.visible),
            TINT => UiValue::Color(self.tint),
            LOD_DISTANCES => UiValue::List(Arc::clone(&self.lod_distances)),
            METADATA => UiValue::Object(Arc::clone(&self.metadata)),
            _ => {
                if let Some(index) = lod_index(path) {
                    return self.lod_distances.get(index).cloned();
                }
                return self
                    .metadata
                    .iter()
                    .find(|(key, _)| map_entry_path(METADATA, key) == path)
                    .map(|(_, value)| value.clone());
            }
        })
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        match (path, value) {
            (POSITION, UiValue::Vec3(value)) if value.iter().all(|axis| axis.is_finite()) => {
                self.position = value;
            }
            (ROTATION, UiValue::Vec4(value)) if value.iter().all(|axis| axis.is_finite()) => {
                self.rotation = value;
            }
            (OFFSET, UiValue::Vec2(value)) if value.iter().all(|axis| axis.is_finite()) => {
                self.offset = value;
            }
            (SIZE, value @ UiValue::F64(_)) => return self.set_field_override(SIZE, Some(value)),
            (VISIBLE, UiValue::Bool(value)) => self.visible = value,
            (TINT, UiValue::Color(value)) if value.to_array().iter().all(|v| v.is_finite()) => {
                if self.tint != value {
                    self.tint = value;
                    self.tint_revision += 1;
                }
            }
            (NOTE, value @ (UiValue::Null | UiValue::Str(_))) => self.note = value,
            (LOD_DISTANCES, UiValue::List(values)) if values.iter().all(valid_distance) => {
                self.lod_distances = values;
            }
            (METADATA, UiValue::Object(values))
                if values.values().all(|v| v.as_str().is_some()) =>
            {
                self.metadata = values;
            }
            (path, value) if valid_distance(&value) => {
                let Some(index) = lod_index(path).filter(|&index| index < self.lod_distances.len())
                else {
                    return false;
                };
                Arc::make_mut(&mut self.lod_distances)[index] = value;
            }
            (path, value @ UiValue::Str(_)) => {
                let Some(key) = self
                    .metadata
                    .keys()
                    .find(|key| map_entry_path(METADATA, key) == path)
                    .cloned()
                else {
                    return false;
                };
                Arc::make_mut(&mut self.metadata).insert(key, value);
            }
            _ => return false,
        }
        true
    }

    fn read_only_reason(&self, path: &str) -> Option<SmolStr> {
        (path == DRAW_DIAMETER).then(|| "Driven by Size".into())
    }

    fn field_override(&self, path: &str) -> Option<Option<UiValue>> {
        (path == SIZE).then(|| self.size_override.map(UiValue::F64))
    }

    fn set_field_override(&mut self, path: &str, value: Option<UiValue>) -> bool {
        if path != SIZE {
            return false;
        }
        self.size_override = match value {
            None => None,
            Some(UiValue::F64(value)) if value.is_finite() => {
                Some(value.clamp(SIZE_LIMITS[0], SIZE_LIMITS[1]))
            }
            _ => return false,
        };
        self.size = self.size_override.unwrap_or(self.prefab_size);
        true
    }

    fn field_keyframe_address(&self, path: &str) -> Option<KeyframeAddress> {
        keyframe_field(path).map(|_| PLAYHEAD)
    }

    fn field_keyframe_at(&self, path: &str, address: KeyframeAddress) -> Option<Option<UiValue>> {
        let path = keyframe_field(path)?;
        Some(self.keyframes.get(&(path, address.0)).cloned())
    }

    fn field_is_animated(&self, path: &str) -> bool {
        self.keyframes.keys().any(|(field, _)| *field == path)
    }

    fn set_field_keyframe_at(
        &mut self,
        path: &str,
        address: KeyframeAddress,
        value: Option<UiValue>,
    ) -> bool {
        let Some(path) = keyframe_field(path) else {
            return false;
        };
        let key = (path, address.0);
        if let Some(value) = value {
            self.keyframes.insert(key, value);
        } else {
            self.keyframes.remove(&key);
        }
        true
    }
}

fn keyframe_field(path: &str) -> Option<&'static str> {
    [SIZE, POSITION, ROTATION]
        .into_iter()
        .find(|field| *field == path)
}

fn lod_index(path: &str) -> Option<usize> {
    path.strip_prefix(LOD_DISTANCES)?
        .strip_prefix('[')?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn valid_distance(value: &UiValue) -> bool {
    matches!(value, UiValue::F64(distance) if distance.is_finite() && *distance >= 0.0)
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
