//! Reflection-driven property inspectors built from the canonical primitives.

use crate::primitives::{DragNumber, Dropdown, NumberRange, Primitive, Widgets};
use fret_core::{
    ActionId, CommitPolicy, EditPhase, InputResponse, NodeId, NodeStyle, PathId, TreeError,
    UiAction, UiTree, WriteBinding,
    layout::{Display, FlexDirection, Length},
};
use fret_data::{
    DataStore, FieldKind, FieldMeta, PathOrigin, UiReflect, UiSchema, UiValue as Value,
};
use smol_str::{SmolStr, format_smolstr};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InspectorError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("inspector field `{0}` must use a host source path")]
    NonHostPath(SmolStr),
}

/// A routed action or an edit already applied to the reflected object and store.
#[derive(Debug, Clone, PartialEq)]
pub enum InspectorAction {
    Forward(UiAction),
    Applied { action: UiAction, before: Value },
}

/// A mounted inspector with retained category and editor nodes.
#[derive(Debug)]
pub struct BuiltInspector {
    pub root: NodeId,
    pub field_nodes: Vec<(SmolStr, NodeId)>,
    categories: HashMap<SmolStr, Category>,
    category_action: ActionId,
    fields: Vec<Field>,
    editors: HashMap<NodeId, (usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
struct Category {
    header: NodeId,
    content: NodeId,
}

#[derive(Debug)]
struct Field {
    path: PathId,
    meta: FieldMeta,
    editors: Vec<NodeId>,
    swatch: Option<NodeId>,
    edit: Option<(NodeId, Value)>,
}

/// Builds the editor for a schema using current values from the store.
pub fn build_inspector(
    tree: &mut UiTree,
    store: &mut DataStore,
    widgets: &mut Widgets,
    schema: &UiSchema,
) -> Result<BuiltInspector, InspectorError> {
    validate_paths(store, schema)?;
    let root = widgets.spawn(tree, None, Primitive::Box, column())?;
    let mut inspector = BuiltInspector {
        root,
        field_nodes: Vec::with_capacity(schema.fields.len()),
        categories: HashMap::new(),
        category_action: store
            .action_interner_mut()
            .intern("fret.inspector.category"),
        fields: Vec::with_capacity(schema.fields.len()),
        editors: HashMap::new(),
    };
    if let Err(error) = inspector.build(tree, store, widgets, schema) {
        widgets.remove(tree, root);
        return Err(error.into());
    }
    Ok(inspector)
}

fn validate_paths(store: &DataStore, schema: &UiSchema) -> Result<(), InspectorError> {
    for field in schema.fields.iter().filter(|field| !field.read_only) {
        if let Some(path) = store.find_path(&field.path) {
            if !store.is_host_source(path) {
                return Err(InspectorError::NonHostPath(field.path.clone()));
            }
        } else if field.path.starts_with('$') || field.path == "ui.input.device" {
            return Err(InspectorError::NonHostPath(field.path.clone()));
        }
    }
    Ok(())
}

impl BuiltInspector {
    /// Seeds the store from a reflected object and mounts the resulting editor.
    pub fn from_reflect(
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        object: &dyn UiReflect,
    ) -> Result<Self, InspectorError> {
        let schema = object.schema();
        validate_paths(store, &schema)?;
        for field in &schema.fields {
            let path = store.path(&field.path);
            if store.origin(path) == Some(PathOrigin::Host) {
                store.set(path, object.get_field(&field.path).unwrap_or_default());
            }
        }
        let mut inspector = build_inspector(tree, store, widgets, &schema)?;
        for field in &mut inspector.fields {
            if field.meta.read_only {
                field.show(
                    tree,
                    widgets,
                    &object.get_field(&field.meta.path).unwrap_or_default(),
                );
            }
        }
        Ok(inspector)
    }

    fn build(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        schema: &UiSchema,
    ) -> Result<(), TreeError> {
        tree.set_key(self.root, format_smolstr!("inspector:{}", schema.type_name))?;
        spawn(
            tree,
            widgets,
            self.root,
            Primitive::Text(schema.type_name.clone()),
        )?;
        for meta in &schema.fields {
            let parent = if let Some(name) = &meta.category {
                self.category(tree, widgets, name)?.content
            } else {
                self.root
            };
            let row = spawn(tree, widgets, parent, Primitive::Box)?;
            tree.set_key(row, meta.path.clone())?;
            spawn(tree, widgets, row, Primitive::Text(meta.label.clone()))?;
            let path = store.path(&meta.path);
            let field = Field::spawn(
                tree,
                widgets,
                row,
                meta,
                path,
                store.get(path).unwrap_or(&Value::Null),
            )?;
            let index = self.fields.len();
            self.editors.extend(
                field
                    .editors
                    .iter()
                    .enumerate()
                    .map(|(axis, &node)| (node, (index, axis))),
            );
            self.field_nodes.push((meta.path.clone(), row));
            self.fields.push(field);
        }
        Ok(())
    }

    fn category(
        &mut self,
        tree: &mut UiTree,
        widgets: &mut Widgets,
        name: &SmolStr,
    ) -> Result<Category, TreeError> {
        if let Some(&category) = self.categories.get(name) {
            return Ok(category);
        }
        let section = widgets.spawn(tree, Some(self.root), Primitive::Box, column())?;
        let button = Primitive::Button {
            label: name.clone(),
            action: Some(self.category_action),
        };
        let header = spawn(tree, widgets, section, button)?;
        let content = widgets.spawn(tree, Some(section), Primitive::Box, column())?;
        let category = Category { header, content };
        self.categories.insert(name.clone(), category);
        Ok(category)
    }

    /// Returns the editor nodes in component order for a reflected path.
    pub fn editor_nodes(&self, path: PathId) -> &[NodeId] {
        self.fields
            .iter()
            .find(|field| field.path == path)
            .map_or(&[], |field| &field.editors)
    }

    /// Returns the category's toggle button and its content container.
    pub fn category_nodes(&self, name: &str) -> Option<(NodeId, NodeId)> {
        self.categories
            .get(name)
            .map(|category| (category.header, category.content))
    }

    /// Routes the queue to completion, including edits generated while closing categories.
    /// Pass the input response on to the host after this returns so it can release pointer lock.
    pub fn drain_actions(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        object: &mut dyn UiReflect,
        response: &mut InputResponse,
        mut emit: impl FnMut(InspectorAction),
    ) {
        while !tree.pending_actions().is_empty() {
            let actions: Vec<_> = tree.drain_actions().collect();
            for action in actions {
                if let Some(action) = self.handle_action(tree, store, widgets, object, action) {
                    emit(action);
                }
            }
        }
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
    }

    /// Record `Applied` in the host's Undo stack using `before` and the canonical value in `action`.
    /// Route `Forward` through the store or the host in the usual way.
    fn handle_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        object: &mut dyn UiReflect,
        action: UiAction,
    ) -> Option<InspectorAction> {
        if let UiAction::Trigger { source, action, .. } = &action
            && *action == self.category_action
            && let Some(category) = self
                .categories
                .values()
                .find(|category| category.header == *source)
        {
            if let Some(mut style) = tree.style(category.content).cloned() {
                style.display = if style.display == Display::None {
                    Display::Flex
                } else {
                    widgets.suspend(tree, category.content);
                    Display::None
                };
                let _ = tree.set_style(category.content, style);
            }
            return None;
        }
        let UiAction::SetPath {
            source,
            path,
            value,
            phase,
            source_kind,
        } = action
        else {
            return Some(InspectorAction::Forward(action));
        };
        let Some(&(index, axis)) = self.editors.get(&source) else {
            return Some(InspectorAction::Forward(UiAction::SetPath {
                source,
                path,
                value,
                phase,
                source_kind,
            }));
        };
        let field = &mut self.fields[index];
        if path != field.path || field.meta.read_only || !store.is_host_source(path) {
            return None;
        }
        let current = object.get_field(&field.meta.path).unwrap_or_default();
        let before = field
            .edit
            .as_ref()
            .map_or_else(|| current.clone(), |(_, before)| before.clone());
        let result = field.edit(object, source, axis, phase, value, &current);
        if phase != EditPhase::Begin {
            let canonical = result.as_ref().map_or(&current, |(value, _)| value);
            store.set(path, canonical.clone());
            field.show(tree, widgets, canonical);
        }
        let (value, phase) = result?;
        Some(InspectorAction::Applied {
            action: UiAction::SetPath {
                source,
                path,
                value,
                phase,
                source_kind,
            },
            before,
        })
    }

    /// Imports external edits, including Undo and Redo, into idle fields and the store.
    pub fn refresh(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        object: &dyn UiReflect,
    ) {
        for field in self.fields.iter().filter(|field| field.edit.is_none()) {
            let value = object.get_field(&field.meta.path).unwrap_or_default();
            field.show(tree, widgets, &value);
            if store.origin(field.path) == Some(PathOrigin::Host) {
                store.set(field.path, value);
            }
        }
    }
}

impl Field {
    fn spawn(
        tree: &mut UiTree,
        widgets: &mut Widgets,
        row: NodeId,
        meta: &FieldMeta,
        path: PathId,
        value: &Value,
    ) -> Result<Self, TreeError> {
        let swatch = if matches!(meta.kind, FieldKind::Color) {
            let style = NodeStyle {
                width: Length::Px(18.0),
                height: Length::Px(18.0),
                background: match value {
                    Value::Color(color) => *color,
                    _ => Default::default(),
                },
                ..Default::default()
            };
            Some(widgets.spawn(tree, Some(row), Primitive::Box, style)?)
        } else {
            None
        };
        let mut editors = Vec::new();
        if meta.read_only {
            editors.push(spawn(tree, widgets, row, Primitive::Text(display(value)))?);
        } else if let Some((labels, speed)) = component_labels(&meta.kind) {
            let range = if swatch.is_some() {
                NumberRange::Float { min: 0.0, max: 1.0 }
            } else {
                NumberRange::Float {
                    min: f64::MIN,
                    max: f64::MAX,
                }
            };
            let values = components(value);
            for (axis, &label) in labels.iter().enumerate() {
                let cell = spawn(tree, widgets, row, Primitive::Box)?;
                spawn(tree, widgets, cell, Primitive::Text(label.into()))?;
                editors.push(spawn(
                    tree,
                    widgets,
                    cell,
                    number(path, Value::F64(values[axis].into()), speed, range),
                )?);
            }
        } else {
            editors.push(spawn(tree, widgets, row, scalar(&meta.kind, path, value))?);
        }
        Ok(Self {
            path,
            meta: meta.clone(),
            editors,
            swatch,
            edit: None,
        })
    }

    fn edit(
        &mut self,
        object: &mut dyn UiReflect,
        source: NodeId,
        axis: usize,
        phase: EditPhase,
        value: Value,
        current: &Value,
    ) -> Option<(Value, EditPhase)> {
        if self
            .edit
            .as_ref()
            .is_some_and(|(owner, _)| *owner != source)
        {
            return None;
        }
        if phase == EditPhase::Begin {
            if self.edit.is_some() {
                return None;
            }
            self.edit = Some((source, current.clone()));
            return Some((current.clone(), phase));
        }
        let finished = matches!(phase, EditPhase::Commit | EditPhase::Cancel)
            .then(|| self.edit.take())
            .flatten();
        let next = if phase == EditPhase::Cancel {
            Some(finished.as_ref()?.1.clone())
        } else {
            edited_value(&self.meta.kind, current, axis, value)
        };
        let name = self.meta.path.as_str();
        let accepted =
            next.filter(|value| *value == *current || object.set_field(name, value.clone()));
        if let Some(value) = accepted {
            let value = object.get_field(name).unwrap_or(value);
            let phase = if phase == EditPhase::Cancel
                && finished.is_some_and(|(_, before)| value != before)
            {
                EditPhase::Commit
            } else {
                phase
            };
            Some((value, phase))
        } else {
            finished.map(|_| (current.clone(), EditPhase::Commit))
        }
    }

    fn show(&self, tree: &mut UiTree, widgets: &mut Widgets, value: &Value) {
        if let Some(swatch) = self.swatch {
            let background = match value {
                Value::Color(color) => *color,
                _ => Default::default(),
            };
            let _ = tree.set_background(swatch, background);
        }
        if self.meta.read_only {
            let _ = tree.set_text(self.editors[0], display(value));
        } else if self.editors.len() > 1 {
            for (&node, channel) in self.editors.iter().zip(components(value)) {
                let _ = widgets.set_value(tree, node, Value::F64(channel.into()));
            }
        } else {
            let node = self.editors[0];
            if !tree.is_text_editing(node) {
                let _ = widgets.set_value(tree, node, value.clone());
            }
        }
    }
}

fn spawn(
    tree: &mut UiTree,
    widgets: &mut Widgets,
    parent: NodeId,
    primitive: Primitive,
) -> Result<NodeId, TreeError> {
    widgets.spawn(tree, Some(parent), primitive, NodeStyle::default())
}

fn column() -> NodeStyle {
    NodeStyle {
        flex_direction: FlexDirection::Column,
        ..Default::default()
    }
}

fn display(value: &Value) -> SmolStr {
    match value {
        Value::Str(text) => SmolStr::from(text.as_ref()),
        Value::Bool(value) => format_smolstr!("{value}"),
        Value::I64(value) => format_smolstr!("{value}"),
        Value::F64(value) => format_smolstr!("{value}"),
        Value::Vec2(value) => format_smolstr!("{value:?}"),
        Value::Vec3(value) => format_smolstr!("{value:?}"),
        Value::Vec4(value) => format_smolstr!("{value:?}"),
        Value::Color(value) => format_smolstr!("{:?}", value.to_array()),
        _ => SmolStr::default(),
    }
}

fn component_labels(kind: &FieldKind) -> Option<(&'static [&'static str], f32)> {
    match *kind {
        FieldKind::Vec2 { drag_speed } => Some((&["X", "Y"], drag_speed)),
        FieldKind::Vec3 { drag_speed } => Some((&["X", "Y", "Z"], drag_speed)),
        FieldKind::Vec4 { drag_speed } => Some((&["X", "Y", "Z", "W"], drag_speed)),
        FieldKind::Color => Some((&["R", "G", "B", "A"], 0.01)),
        _ => None,
    }
}

fn components(value: &Value) -> [f32; 4] {
    match *value {
        Value::Vec2([x, y]) => [x, y, 0.0, 0.0],
        Value::Vec3([x, y, z]) => [x, y, z, 0.0],
        Value::Vec4(values) => values,
        Value::Color(color) => color.to_array(),
        _ => [0.0; 4],
    }
}

fn edited_value(kind: &FieldKind, current: &Value, axis: usize, value: Value) -> Option<Value> {
    Some(match (kind, value) {
        (FieldKind::Bool, value @ Value::Bool(_)) | (FieldKind::String, value @ Value::Str(_)) => {
            value
        }
        (FieldKind::Enum(options), Value::Str(text))
            if options.iter().any(|option| option == text.as_ref()) =>
        {
            Value::Str(text)
        }
        (FieldKind::Int { min, max }, Value::I64(value)) => Value::I64(
            value
                .max(min.unwrap_or(i64::MIN))
                .min(max.unwrap_or(i64::MAX)),
        ),
        (FieldKind::Float { min, max, .. }, Value::F64(value)) if value.is_finite() => Value::F64(
            value
                .max(
                    min.filter(|value| value.is_finite())
                        .unwrap_or(f64::NEG_INFINITY),
                )
                .min(
                    max.filter(|value| value.is_finite())
                        .unwrap_or(f64::INFINITY),
                ),
        ),
        (kind, Value::F64(value))
            if component_labels(kind).is_some() && (value as f32).is_finite() =>
        {
            let mut values = components(current);
            let value = value as f32;
            values[axis] = if matches!(kind, FieldKind::Color) {
                value.clamp(0.0, 1.0)
            } else {
                value
            };
            let [x, y, z, w] = values;
            match kind {
                FieldKind::Vec2 { .. } => Value::Vec2([x, y]),
                FieldKind::Vec3 { .. } => Value::Vec3([x, y, z]),
                FieldKind::Vec4 { .. } => Value::Vec4(values),
                FieldKind::Color => {
                    let mut color = match current {
                        Value::Color(color) => *color,
                        _ => Default::default(),
                    };
                    [color.r, color.g, color.b, color.a] = [x, y, z, w];
                    Value::Color(color)
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn scalar(kind: &FieldKind, path: PathId, value: &Value) -> Primitive {
    match kind {
        FieldKind::Bool => Primitive::Toggle {
            checked: *value == Value::Bool(true),
            path: Some(path),
        },
        FieldKind::Int { min, max } => number(
            path,
            value.clone(),
            1.0,
            NumberRange::Integer {
                min: min.unwrap_or(i64::MIN),
                max: max.unwrap_or(i64::MAX),
            },
        ),
        FieldKind::Float {
            min,
            max,
            drag_speed,
        } => number(
            path,
            value.clone(),
            *drag_speed,
            NumberRange::Float {
                min: min.unwrap_or(f64::MIN),
                max: max.unwrap_or(f64::MAX),
            },
        ),
        FieldKind::String => Primitive::TextInput {
            value: value.as_str().unwrap_or_default().into(),
            binding: Some(WriteBinding {
                path,
                commit: CommitPolicy::Session,
            }),
        },
        FieldKind::Enum(options) => Primitive::Dropdown(Dropdown {
            options: options.clone(),
            selected: options
                .iter()
                .position(|option| Some(option.as_str()) == value.as_str()),
            path: Some(path),
        }),
        _ => Primitive::Text(display(value)),
    }
}

fn number(path: PathId, value: Value, speed: f32, range: NumberRange) -> Primitive {
    Primitive::DragNumber(DragNumber {
        value,
        range,
        speed,
        path: Some(path),
    })
}
