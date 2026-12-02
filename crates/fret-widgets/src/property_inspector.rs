//! Reflection-driven property editors.

use crate::primitives::{
    DragNumber, Dropdown, MenuItem, NumberFormat, NumberRange, Primitive, Widgets,
};
use fret_core::{
    ActionId, CommitPolicy, EditMode, EditPhase, InputResponse, NodeId, NodeKind, NodeStyle,
    PathId, PseudoState, TreeError, UiAction, UiTree, WriteBinding,
    layout::{Display, FlexDirection, Length},
    semantics::SemanticsFlags,
    value::VectorChannel,
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, FieldMeta, PathOrigin, UiReflect, UiSchema,
    UiValue as Value,
};
use smol_str::{SmolStr, format_smolstr};
use std::collections::HashMap;
use thiserror::Error;

mod document;
mod selection;

pub use document::{InspectTarget, InspectorEdit, InspectorReplayError, TargetId};
use selection::Selection;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InspectorError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("inspector field `{0}` must use a host source path")]
    NonHostPath(SmolStr),
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error("the Studio skin must project PropertyRow's label and control")]
    Skin,
    #[error("this inspector has no document selection")]
    NoSelection,
    #[error("inspector target {0:?} is missing")]
    MissingTarget(TargetId),
    #[error("inspector target {0:?} is selected more than once")]
    DuplicateTarget(TargetId),
    #[error("could not restore the inspector preview of `{path}` on targets {failed:?}")]
    PreviewRollback {
        path: SmolStr,
        failed: Vec<TargetId>,
        /// The surviving changes, for callers that close an inspector without its history.
        remaining: InspectorEdit,
    },
    #[error(transparent)]
    Replay(#[from] InspectorReplayError),
}

/// A routed action or an edit already applied to the reflected object and store.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum InspectorAction {
    Forward(UiAction),
    Applied {
        action: UiAction,
        before: Value,
    },
    /// The selection handled this action and recorded any committed changes in document history.
    BatchApplied(UiAction),
}

/// Agreement across every selected target for a field or a component of a vector or color.
#[derive(Debug, Clone, PartialEq)]
pub enum Consensus {
    Same(Value),
    Mixed,
}

impl Consensus {
    fn display(self) -> Value {
        match self {
            Self::Same(value) => value,
            Self::Mixed => Value::Null,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum CollectionEdit {
    SetPresent(bool),
    ListPushDefault,
    ListRemove(usize),
    ListMove { from: usize, to: usize },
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
    selection: Option<Selection>,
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
    axis_paths: Vec<PathId>,
    swatch: Option<NodeId>,
    edit: Option<FieldEdit>,
    published: Vec<Value>,
}

#[derive(Debug)]
struct FieldEdit {
    owner: NodeId,
    before: Value,
    last_live: Option<Value>,
}

/// Builds the editor for a schema using current values from the store.
pub fn build_inspector(
    tree: &mut UiTree,
    store: &mut DataStore,
    widgets: &mut Widgets,
    schema: &UiSchema,
) -> Result<BuiltInspector, InspectorError> {
    if !widgets.owns_tree(tree) {
        return Err(TreeError::ForeignTree.into());
    }
    validate_paths(store, schema)?;
    let root = tree.spawn(NodeKind::Box, column());
    let mut inspector = BuiltInspector {
        root,
        field_nodes: Vec::with_capacity(schema.fields.len()),
        categories: HashMap::new(),
        category_action: store
            .action_interner_mut()
            .intern("fret.inspector.category"),
        fields: Vec::with_capacity(schema.fields.len()),
        editors: HashMap::new(),
        selection: None,
    };
    if let Err(error) = inspector.build(tree, store, widgets, schema) {
        let _ = widgets.remove(tree, root);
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
    /// Retires a store-backed inspector. For document selections, use `close_targets`.
    pub fn close(self, tree: &mut UiTree, widgets: &mut Widgets) {
        let _ = widgets.remove(tree, self.root);
    }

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
                let _ = store.set(path, object.get_field(&field.path).unwrap_or_default());
            }
        }
        let mut inspector = build_inspector(tree, store, widgets, &schema)?;
        for field in &mut inspector.fields {
            if field.meta.read_only {
                field.show(
                    tree,
                    widgets,
                    &object.get_field(&field.meta.path).unwrap_or_default(),
                    None,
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
        tree.node_mut(self.root)
            .and_then(|mut node| node.set_key(format_smolstr!("inspector:{}", schema.type_name)))?;
        spawn_node(tree, self.root, NodeKind::Text(schema.type_name.clone()))?;
        for meta in &schema.fields {
            let parent = if let Some(name) = &meta.category {
                self.category(tree, widgets, name)?.content
            } else {
                self.root
            };
            let row = spawn_node(tree, parent, NodeKind::Box)?;
            tree.node_mut(row)
                .and_then(|mut node| node.set_key(meta.path.clone()))?;
            let label = spawn_node(tree, row, NodeKind::Text(field_label(meta)))?;
            let path = store.path(&meta.path);
            let field = Field::spawn(
                tree,
                widgets,
                row,
                meta,
                (path, Vec::new()),
                store.get(path).unwrap_or(&Value::Null),
            )?;
            label_control(tree, row, label, meta.tooltip.as_ref())?;
            field.label_editors(tree, label)?;
            self.push_field(meta.path.clone(), row, field);
        }
        Ok(())
    }

    fn push_field(&mut self, key: SmolStr, row: NodeId, field: Field) {
        let index = self.fields.len();
        self.editors.extend(
            field
                .editors
                .iter()
                .enumerate()
                .map(|(axis, &node)| (node, (index, axis))),
        );
        self.field_nodes.push((key, row));
        self.fields.push(field);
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
        let section = tree.spawn_child(self.root, NodeKind::Box, column())?;
        let button = Primitive::Button {
            label: name.clone(),
            action: Some(self.category_action),
        };
        let header = widgets.spawn(tree, Some(section), button, NodeStyle::default())?;
        let content = tree.spawn_child(section, NodeKind::Box, column())?;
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

    /// Returns the actual editor for a reflected field or an individual vector/color channel.
    pub fn editor_node(&self, field: &str, channel: Option<VectorChannel>) -> Option<NodeId> {
        let field = self.field(field)?;
        match channel {
            None if field.meta.read_only || field.meta.kind.channels().is_empty() => {
                field.editors.first().copied()
            }
            Some(channel) if !field.meta.read_only && field.channel(channel.index()).is_some() => {
                field.editors.get(channel.index()).copied()
            }
            _ => None,
        }
    }

    pub fn field_meta(&self, name: &str) -> Option<&FieldMeta> {
        Some(&self.field(name)?.meta)
    }

    pub fn field_path(&self, name: &str) -> Option<PathId> {
        Some(self.field(name)?.path)
    }

    pub fn axis_path(&self, name: &str, axis: usize) -> Option<PathId> {
        let field = self.field(name)?;
        field.editors.get(axis).map(|_| field.editor_path(axis))
    }

    fn field(&self, name: &str) -> Option<&Field> {
        let index = self.field_nodes.iter().position(|(key, _)| key == name)?;
        self.fields.get(index)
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
            if let Some(mut style) = tree.style(category.content) {
                style.display = if style.display == Display::None {
                    Display::Flex
                } else {
                    widgets.suspend(tree, category.content);
                    Display::None
                };
                let _ = tree
                    .node_mut(category.content)
                    .and_then(|mut node| node.set_style(style));
            }
            return None;
        }
        let UiAction::SetPath {
            source,
            path,
            ref mode,
            phase,
            source_kind,
            seat,
            surface,
            tx,
            channel,
        } = action
        else {
            return Some(InspectorAction::Forward(action));
        };
        let Some(&(index, axis)) = self.editors.get(&source) else {
            return Some(InspectorAction::Forward(action));
        };
        let field = &mut self.fields[index];
        if path != field.path || field.meta.read_only || !store.is_host_source(path) {
            return None;
        }
        let current = object.get_field(&field.meta.path).unwrap_or_default();
        let before = field
            .edit
            .as_ref()
            .map_or_else(|| current.clone(), |edit| edit.before.clone());
        let result = field.edit(object, source, axis, phase, mode, &current);
        if phase != EditPhase::Begin {
            let canonical = result.as_ref().map_or(&current, |(value, _)| value);
            let _ = store.set(path, canonical.clone());
            let preview = match (phase, mode, &result) {
                (EditPhase::Live, EditMode::Absolute(requested), Some(_)) => {
                    Some((source, requested))
                }
                _ => None,
            };
            field.show(tree, widgets, canonical, preview);
        }
        let (value, phase) = result?;
        Some(InspectorAction::Applied {
            action: UiAction::SetPath {
                source,
                path,
                mode: EditMode::Absolute(value),
                phase,
                source_kind,
                seat,
                surface,
                tx,
                channel,
            },
            before,
        })
    }

    /// Imports external edits, including Undo and Redo, into fields and the store.
    pub fn refresh(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        object: &dyn UiReflect,
    ) {
        for field in &self.fields {
            if field
                .edit
                .as_ref()
                .is_some_and(|edit| !widgets.has_number_draft(edit.owner))
            {
                continue;
            }
            let value = object.get_field(&field.meta.path).unwrap_or_default();
            field.show(tree, widgets, &value, None);
            if store.origin(field.path) == Some(PathOrigin::Host) {
                let _ = store.set(field.path, value);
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
        (path, axis_paths): (PathId, Vec<PathId>),
        value: &Value,
    ) -> Result<Self, TreeError> {
        let swatch = if is_color(&meta.kind) {
            let style = NodeStyle::default().with(|style| {
                style.width = Length::Px(18.0);
                style.height = Length::Px(18.0);
                style.background = match value {
                    Value::Color(color) => *color,
                    _ => Default::default(),
                };
            });
            Some(tree.spawn_child(row, NodeKind::Box, style)?)
        } else {
            None
        };
        let mut editors = Vec::new();
        if meta.read_only {
            let node = tree.spawn_child(
                row,
                NodeKind::Text(display(value)),
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            )?;
            tree.set_pseudo_state(node, PseudoState::READ_ONLY, true);
            tree.set_text_selectable(node, true);
            editors.push(node);
        } else if let Some(speed) = drag_speed(&meta.kind) {
            let range = if swatch.is_some() {
                NumberRange::float(Some(0.0), Some(1.0))
            } else {
                NumberRange::float(None, None)
            };
            let values = components(value);
            for (axis, channel) in meta.kind.channels().iter().enumerate() {
                let cell = spawn_node(tree, row, NodeKind::Box)?;
                spawn_node(tree, cell, NodeKind::Text(channel.label.into()))?;
                editors.push(widgets.spawn(
                    tree,
                    Some(cell),
                    number(
                        meta,
                        axis_paths.get(axis).copied().unwrap_or(path),
                        Value::F64(values[axis].into()),
                        speed,
                        range,
                    ),
                    NodeStyle::default(),
                )?);
            }
        } else if let Some(primitive) = scalar(meta, path, value) {
            editors.push(widgets.spawn(tree, Some(row), primitive, NodeStyle::default())?);
        } else {
            editors.push(spawn_node(tree, row, NodeKind::Text(display(value)))?);
        }
        Ok(Self {
            path,
            meta: meta.clone(),
            editors,
            axis_paths,
            swatch,
            edit: None,
            published: Vec::new(),
        })
    }

    fn label_editors(&self, tree: &mut UiTree, label: NodeId) -> Result<(), TreeError> {
        for &editor in &self.editors {
            label_control(tree, editor, label, self.meta.tooltip.as_ref())?;
            if self.meta.read_only {
                let mut semantics = tree.authored_semantics(editor).cloned().unwrap_or_default();
                semantics.flags |= SemanticsFlags::READ_ONLY;
                tree.node_mut(editor)?.set_semantics(Some(semantics))?;
            }
        }
        Ok(())
    }

    fn editor_path(&self, axis: usize) -> PathId {
        self.axis_paths.get(axis).copied().unwrap_or(self.path)
    }

    fn edit(
        &mut self,
        object: &mut dyn UiReflect,
        source: NodeId,
        axis: usize,
        phase: EditPhase,
        mode: &EditMode,
        current: &Value,
    ) -> Option<(Value, EditPhase)> {
        if self.edit.as_ref().is_some_and(|edit| edit.owner != source) {
            return None;
        }
        if phase == EditPhase::Begin {
            if self.edit.is_some() {
                return None;
            }
            self.edit = Some(FieldEdit {
                owner: source,
                before: current.clone(),
                last_live: None,
            });
            return Some((current.clone(), phase));
        }
        let finished = matches!(phase, EditPhase::Commit | EditPhase::Cancel)
            .then(|| self.edit.take())
            .flatten();
        let next = match (phase, mode) {
            (EditPhase::Cancel, _) => self.rollback_value(axis, current, finished.as_ref()?),
            (_, EditMode::Absolute(value)) => {
                edited_value(&self.meta.kind, current, axis, value.clone())
            }
            (_, EditMode::RelativeDelta(_)) => {
                let baseline = &self.edit.as_ref().or(finished.as_ref())?.before;
                mode.apply_to(&self.editor_value(axis, baseline))
                    .and_then(|value| edited_value(&self.meta.kind, current, axis, value))
            }
        };
        let name = self.meta.path.as_str();
        let accepted =
            next.filter(|value| *value == *current || object.set_field(name, value.clone()));
        if let Some(requested) = accepted {
            let value = object.get_field(name).unwrap_or_else(|| requested.clone());
            let phase = if phase == EditPhase::Cancel && value != requested {
                EditPhase::Commit
            } else {
                phase
            };
            if phase == EditPhase::Live
                && let Some(edit) = &mut self.edit
            {
                edit.last_live = Some(value.clone());
            }
            Some((value, phase))
        } else {
            finished.map(|_| (current.clone(), EditPhase::Commit))
        }
    }

    fn rollback_value(&self, axis: usize, current: &Value, edit: &FieldEdit) -> Option<Value> {
        self.rollback(
            axis,
            current,
            &edit.before,
            edit.last_live.as_ref().unwrap_or(&edit.before),
        )
    }

    fn rollback(
        &self,
        axis: usize,
        current: &Value,
        before: &Value,
        last: &Value,
    ) -> Option<Value> {
        if !self.is_numeric() || current == last {
            return Some(before.clone());
        }
        if self.editor_value(axis, current) != self.editor_value(axis, last) {
            return Some(current.clone());
        }
        edited_value(
            &self.meta.kind,
            current,
            axis,
            self.editor_value(axis, before),
        )
    }

    fn is_numeric(&self) -> bool {
        self.editors.len() > 1
            || matches!(
                self.meta.kind,
                FieldKind::Float { .. } | FieldKind::Int { .. }
            )
    }

    fn channel(&self, axis: usize) -> Option<VectorChannel> {
        self.meta.kind.channels().get(axis).map(|meta| meta.channel)
    }

    fn editor_value(&self, axis: usize, value: &Value) -> Value {
        self.channel(axis).map_or_else(
            || value.clone(),
            |channel| document::project(value, channel).unwrap_or_default(),
        )
    }

    fn show(
        &self,
        tree: &mut UiTree,
        widgets: &mut Widgets,
        value: &Value,
        preview: Option<(NodeId, &Value)>,
    ) {
        if let Some(swatch) = self.swatch {
            let background = match value {
                Value::Color(color) => *color,
                _ => Default::default(),
            };
            let _ = tree
                .node_mut(swatch)
                .and_then(|mut node| node.set_background(background));
        }
        if self.meta.read_only {
            let _ = tree
                .node_mut(self.editors[0])
                .and_then(|mut node| node.set_text(display(value)));
        } else {
            for (axis, &node) in self.editors.iter().enumerate() {
                let value = self.editor_value(axis, value);
                if let Some((source, requested)) = preview
                    && source == node
                    && widgets.acknowledge_number_preview(tree, node, requested, &value)
                {
                    continue;
                }
                let _ = widgets.set_value(tree, node, value);
            }
        }
    }
}

fn spawn_node(tree: &mut UiTree, parent: NodeId, kind: NodeKind) -> Result<NodeId, TreeError> {
    tree.spawn_child(parent, kind, NodeStyle::default())
}

fn column() -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.flex_direction = FlexDirection::Column;
    })
}

fn field_label(meta: &FieldMeta) -> SmolStr {
    if meta.label.is_empty() {
        meta.path.clone()
    } else {
        meta.label.clone()
    }
}

fn label_control(
    tree: &mut UiTree,
    target: NodeId,
    label: NodeId,
    tooltip: Option<&SmolStr>,
) -> Result<(), TreeError> {
    let mut semantics = tree.authored_semantics(target).cloned().unwrap_or_default();
    semantics.labelled_by = Some(label);
    if let Some(tooltip) = tooltip {
        semantics.description = Some(tooltip.clone());
    }
    tree.node_mut(target)?.set_semantics(Some(semantics))
}

fn display(value: &Value) -> SmolStr {
    match value {
        Value::Null => "—".into(),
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

fn is_color(kind: &FieldKind) -> bool {
    matches!(kind, FieldKind::Color | FieldKind::Rgb)
}

fn drag_speed(kind: &FieldKind) -> Option<f32> {
    match *kind {
        FieldKind::Vec2 { drag_speed }
        | FieldKind::Vec3 { drag_speed }
        | FieldKind::Vec4 { drag_speed } => Some(drag_speed),
        FieldKind::Color | FieldKind::Rgb => Some(0.01),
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
        (kind, Value::F64(value)) if !kind.channels().is_empty() && (value as f32).is_finite() => {
            let value = value as f32;
            let value = if is_color(kind) {
                value.clamp(0.0, 1.0)
            } else {
                value
            };
            document::replace(
                current,
                kind.channels().get(axis)?.channel,
                &Value::F64(value.into()),
            )?
        }
        _ => return None,
    })
}

fn scalar(meta: &FieldMeta, path: PathId, value: &Value) -> Option<Primitive> {
    Some(match &meta.kind {
        FieldKind::Bool => {
            Primitive::Toggle(crate::Toggle::new(*value == Value::Bool(true), Some(path)))
        }
        FieldKind::Int { min, max } => number(
            meta,
            path,
            value.clone(),
            1.0,
            NumberRange::integer(*min, *max),
        ),
        FieldKind::Float {
            min,
            max,
            drag_speed,
        } => number(
            meta,
            path,
            value.clone(),
            *drag_speed,
            NumberRange::float(*min, *max),
        ),
        FieldKind::String => Primitive::TextInput {
            value: value.as_str().unwrap_or_default().into(),
            binding: Some(WriteBinding {
                path,
                commit: CommitPolicy::Session,
            }),
        },
        FieldKind::Enum(options) => Primitive::Dropdown(Dropdown {
            items: options.iter().cloned().map(MenuItem::option).collect(),
            selected: options
                .iter()
                .find(|option| Some(option.as_str()) == value.as_str())
                .cloned(),
            path: Some(path),
        }),
        _ => return None,
    })
}

fn number(
    meta: &FieldMeta,
    path: PathId,
    value: Value,
    speed: f32,
    range: NumberRange,
) -> Primitive {
    Primitive::DragNumber(DragNumber {
        value,
        range,
        speed,
        path: Some(path),
        format: NumberFormat {
            precision: meta.precision,
            unit: meta.unit.clone(),
            step: meta.step,
        },
    })
}
