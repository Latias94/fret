//! Reflection-driven property editors and the live `.fret` visual inspector.

use crate::primitives::{DragNumber, Dropdown, MenuItem, NumberRange, Primitive, Widgets};
use fret_core::{
    ActionId, CommitPolicy, EditMode, EditPhase, InputEvent, InputResponse, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerEvents, PointerId, PseudoState, Transform2d,
    TreeError, UiAction, UiTree, WriteBinding,
    behaviors::{Layer, LayerKind},
    input::KeyCode,
    layout::{BoxModel, Display, FlexDirection, Length},
    observe::{CoreFrameStats, SnapshotMode, UiSnapshot},
    semantics::{SemanticsFlags, SemanticsNode, SourceSpan},
    text::TextLayoutCache,
};
use fret_data::{
    BlueprintDraft, DataStore, FieldKind, FieldMeta, MountId, NodeAddress, PatchOp, PathOrigin,
    SandboxPolicy, UiReflect, UiSchema, UiValue as Value, ValidationIssue,
    blueprint::{BlueprintEntry, BlueprintError, PropExpr, parse_blueprint},
    patch::{MountOptions, MountedBlueprint, canonical_property},
};
use fret_render::{BatchBreakCounts, BatchBreakReason, Color};
use smol_str::{SmolStr, format_smolstr};
use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicU64, Ordering},
};
use thiserror::Error;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InspectorError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("inspector field `{0}` must use a host source path")]
    NonHostPath(SmolStr),
}

/// A routed action or an edit already applied to the reflected object and store.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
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
    edit: Option<FieldEdit>,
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
    /// Retires editors and their theme subscriptions with the inspector root.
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
            spawn_node(tree, row, NodeKind::Text(meta.label.clone()))?;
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
        path: PathId,
        value: &Value,
    ) -> Result<Self, TreeError> {
        let swatch = if matches!(meta.kind, FieldKind::Color) {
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
            editors.push(spawn_node(tree, row, NodeKind::Text(display(value)))?);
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
                let cell = spawn_node(tree, row, NodeKind::Box)?;
                spawn_node(tree, cell, NodeKind::Text(label.into()))?;
                editors.push(widgets.spawn(
                    tree,
                    Some(cell),
                    number(path, Value::F64(values[axis].into()), speed, range),
                    NodeStyle::default(),
                )?);
            }
        } else if let Some(primitive) = scalar(&meta.kind, path, value) {
            editors.push(widgets.spawn(tree, Some(row), primitive, NodeStyle::default())?);
        } else {
            editors.push(spawn_node(tree, row, NodeKind::Text(display(value)))?);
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
        let last = edit.last_live.as_ref().unwrap_or(&edit.before);
        let numeric = self.editors.len() > 1
            || matches!(
                self.meta.kind,
                FieldKind::Float { .. } | FieldKind::Int { .. }
            );
        if !numeric || current == last {
            return Some(edit.before.clone());
        }
        if self.editor_value(axis, current) != self.editor_value(axis, last) {
            return Some(current.clone());
        }
        edited_value(
            &self.meta.kind,
            current,
            axis,
            self.editor_value(axis, &edit.before),
        )
    }

    fn editor_value(&self, axis: usize, value: &Value) -> Value {
        if self.editors.len() > 1 {
            Value::F64(f64::from(components(value)[axis]))
        } else {
            value.clone()
        }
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

fn scalar(kind: &FieldKind, path: PathId, value: &Value) -> Option<Primitive> {
    Some(match kind {
        FieldKind::Bool => {
            Primitive::Toggle(crate::Toggle::new(*value == Value::Bool(true), Some(path)))
        }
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
            items: options.iter().cloned().map(MenuItem::option).collect(),
            selected: options
                .iter()
                .position(|option| Some(option.as_str()) == value.as_str()),
            path: Some(path),
        }),
        _ => return None,
    })
}

fn number(path: PathId, value: Value, speed: f32, range: NumberRange) -> Primitive {
    Primitive::DragNumber(DragNumber {
        value,
        range,
        speed,
        path: Some(path),
    })
}

static VISUAL_MOUNT: AtomicU64 = AtomicU64::new(1);
const KDL_NEWLINES: [char; 7] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
];

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VisualInspectorError {
    #[error(transparent)]
    Source(#[from] BlueprintError),
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("no authored node is selected")]
    NoSelection,
    #[error("expected an editable CSS-style property and one single-line KDL literal")]
    Property,
    #[error("patch rejected: {0:?}")]
    Patch(Vec<ValidationIssue>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VisualAction {
    Handled,
    Forward,
    Close,
}

#[derive(Debug, Default)]
struct PropertyDiff {
    tag: SmolStr,
    key: Option<SmolStr>,
    new_values: Vec<(SmolStr, String)>,
}

/// A `.fret` overlay for picking, inspecting, and editing the live tree.
#[derive(Debug)]
pub struct VisualInspector {
    surface: NodeId,
    panel: MountedBlueprint,
    selected: Option<NodeId>,
    outline: [NodeId; 4],
    outline_rects: Option<BoxModel>,
    picking: bool,
    picked_pointer: Option<PointerId>,
    forced: Option<(NodeId, PseudoState)>,
    changes: BTreeMap<(u32, usize), PropertyDiff>,
    layout_pending: bool,
}

impl VisualInspector {
    pub fn mount(
        tree: &mut UiTree,
        surface: NodeId,
        store: &mut DataStore,
    ) -> Result<Self, VisualInspectorError> {
        tree.kind(surface).ok_or(TreeError::MissingNode)?;
        let blueprint = parse_blueprint(include_str!("visual_inspector.fret"))?;
        let sequence = VISUAL_MOUNT.fetch_add(1, Ordering::Relaxed);
        let namespace = MountId(format_smolstr!("fret.visual.{sequence}"));
        let panel = blueprint.compile(&[])?.mount(
            tree,
            store,
            "VisualInspector",
            MountOptions {
                namespace: Some(namespace),
                track_changes: true,
            },
        )?;
        let root = panel.root();
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(debug_semantics())))
            .unwrap_or_default();
        let mut style = tree.style(root).unwrap_or_default();
        style.width = Length::Px(318.0);
        style.flex_direction = FlexDirection::Column;
        tree.node_mut(root)
            .and_then(|mut node| node.set_style(style))?;
        tree.node_mut(root).and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [16.0, 54.0],
                ..Default::default()
            })
        })?;
        let colors = [
            [230, 176, 99],
            [241, 220, 139],
            [112, 201, 146],
            [100, 173, 231],
        ];
        let mut outline = [NodeId::default(); 4];
        for (outline, [r, g, b]) in outline.iter_mut().zip(colors) {
            let color = Color::from_srgb8(r, g, b, 255);
            let node = tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.display = Display::None;
                    style.pointer_events = PointerEvents::None;
                    style.background = color.modulate_alpha(0.08);
                    style.border_color = color;
                    style.border_width = 1.0;
                }),
            );
            tree.node_mut(node)
                .and_then(|mut node| node.set_semantics(Some(debug_semantics())))
                .unwrap_or_default();
            tree.open_layer(surface, visual_layer(node))?;
            *outline = node;
        }
        tree.open_layer(surface, visual_layer(root))?;
        Ok(Self {
            surface,
            panel,
            selected: None,
            outline,
            outline_rects: None,
            picking: false,
            picked_pointer: None,
            forced: None,
            changes: BTreeMap::new(),
            layout_pending: true,
        })
    }

    pub fn root(&self) -> NodeId {
        self.panel.root()
    }

    pub fn namespace(&self) -> &MountId {
        self.panel.namespace()
    }

    fn set_visual(&self, store: &mut DataStore, name: &str, value: impl Into<std::sync::Arc<str>>) {
        if let Some(path) = store.find_path(&self.namespace().qualify(name)) {
            let _ = store.set(path, Value::Str(value.into()));
        }
    }

    fn visual_text<'a>(&self, store: &'a DataStore, name: &str) -> &'a str {
        store
            .find_path(&self.namespace().qualify(name))
            .and_then(|id| store.get(id))
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub fn selected(&self) -> Option<NodeId> {
        self.selected
    }

    /// Intercepts a pick before dispatch. Plain Escape or window blur restores the panel.
    pub fn pick_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        root: NodeId,
        event: &InputEvent,
    ) -> Result<bool, VisualInspectorError> {
        self.check_tree(tree)?;
        use InputEvent::*;
        Ok(match *event {
            PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            }
            | PointerCancel { id }
                if self.picked_pointer == Some(id) =>
            {
                self.picked_pointer = None;
                true
            }
            PointerDown {
                button: PointerButton::Primary,
                id,
                point: [x, y],
            } if self.picking => {
                self.clear_preview(tree, store, mounted);
                self.selected = tree.inspect_hit_test(root, [x, y]);
                self.set_picking(tree, false)?;
                self.picked_pointer = Some(id);
                self.describe(tree, store, mounted);
                true
            }
            _ if self.picking
                && (matches!(event, Cancel { .. })
                    || matches!(event, KeyDown { stroke, repeat: false }
                        if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())) =>
            {
                self.set_picking(tree, false)?;
                true
            }
            WindowFocus(false) => {
                self.picked_pointer = None;
                self.set_picking(tree, false)?;
                false
            }
            _ => false,
        })
    }

    fn check_tree(&self, tree: &UiTree) -> Result<(), TreeError> {
        if self.panel.tree_id() != tree.id() {
            return Err(TreeError::ForeignTree);
        }
        Ok(())
    }

    fn set_picking(&mut self, tree: &mut UiTree, enabled: bool) -> Result<(), TreeError> {
        if self.picking == enabled {
            return Ok(());
        }
        tree.kind(self.surface).ok_or(TreeError::MissingNode)?;
        let display = if enabled {
            Display::None
        } else {
            Display::Flex
        };
        tree.node_mut(self.root())
            .and_then(|mut node| node.edit_style(|style| style.display = display))?;
        self.picking = enabled;
        self.sync_outline(tree)?;
        if !enabled {
            tree.open_layer(self.surface, visual_layer(self.root()))?;
        }
        Ok(())
    }

    /// Captures the inspected UI with debug overlays removed and secret content redacted.
    pub fn snapshot(&self, tree: &UiTree) -> UiSnapshot {
        let mut snapshot = tree.snapshot(SnapshotMode::Inspector);
        snapshot
            .nodes
            .retain(|node| !node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY));
        snapshot.focused = snapshot.focused.filter(|&id| {
            !tree
                .semantic_flags(id)
                .contains(SemanticsFlags::DEBUG_OVERLAY)
        });
        snapshot
    }

    /// Refreshes the retained outline after layout and reports whether it changed.
    pub fn sync_outline(&mut self, tree: &mut UiTree) -> Result<bool, TreeError> {
        self.check_tree(tree)?;
        tree.kind(self.surface).ok_or(TreeError::MissingNode)?;
        let rects = self
            .selected
            .filter(|&id| {
                !self.picking
                    && !tree
                        .semantic_flags(id)
                        .intersects(SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::HIDDEN)
            })
            .and_then(|id| tree.box_model(id));
        if rects == self.outline_rects {
            return Ok(false);
        }
        for (index, id) in self.outline.into_iter().enumerate() {
            let mut style = tree.style(id).ok_or(TreeError::MissingNode)?;
            if let Some(rect) = rects.map(|boxes| boxes.rects()[index]) {
                style.display = Display::Flex;
                style.width = Length::Px(rect.width);
                style.height = Length::Px(rect.height);
                tree.node_mut(id).and_then(|mut node| {
                    node.set_transform(Transform2d {
                        translate: [rect.x, rect.y],
                        ..Default::default()
                    })
                })?;
            } else {
                style.display = Display::None;
            }
            tree.node_mut(id)
                .and_then(|mut node| node.set_style(style))?;
            if rects.is_some() {
                tree.open_layer(self.surface, visual_layer(id))?;
            }
        }
        self.outline_rects = rects;
        Ok(true)
    }

    /// Receives both the observer counters and the renderer histogram without a GPU dependency.
    pub fn set_stats(
        &self,
        store: &mut DataStore,
        core: CoreFrameStats,
        batch_breaks: BatchBreakCounts,
    ) {
        use BatchBreakReason::*;
        let [pipeline, texture, order, transform, barrier, scissor] = [
            PipelineKind,
            TextureOrAtlasPage,
            OverlapOrder,
            TransformChange,
            Barrier,
            HardwareScissor,
        ]
        .map(|reason| batch_breaks.count(reason));
        self.set_visual(
            store,
            "stats",
            format!(
                "{} nodes · {} layouts · {} draws · {} glyphs\nBatch breaks  pipeline {pipeline} · texture {texture} · order {order} · transform {transform} · barrier {barrier} · scissor {scissor}",
                core.live_nodes, core.layout_passes, core.draw_commands, core.glyphs
            ),
        );
    }

    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BlueprintError> {
        self.panel.flush(tree, store).map(drop)
    }

    /// Refreshes the outline and requests a follow-up frame after mounting or editing.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<bool, VisualInspectorError> {
        self.flush(tree, store)?;
        Ok(self.sync_outline(tree)? | std::mem::take(&mut self.layout_pending))
    }

    pub fn close(
        mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        text: &mut TextLayoutCache,
    ) -> Result<(), VisualInspectorError> {
        self.check_tree(tree)?;
        self.clear_preview(tree, store, mounted);
        for node in self.outline {
            let _ = tree.remove_subtree(node);
        }
        // Newly mounted nodes may already have been shaped before the first delta was read.
        self.panel.take_delta(store);
        for id in self.panel.unmount(tree, store).removed {
            text.remove((tree.id(), id));
        }
        Ok(())
    }

    pub fn edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        name: &str,
        literal: &str,
    ) -> Result<(), VisualInspectorError> {
        self.check_tree(tree)?;
        let id = self
            .selected
            .filter(|&id| {
                tree.kind(id).is_some()
                    && !tree.semantic_flags(id).intersects(
                        SemanticsFlags::SECRET
                            | SemanticsFlags::HIDDEN
                            | SemanticsFlags::DEBUG_OVERLAY,
                    )
            })
            .ok_or(VisualInspectorError::NoSelection)?;
        let span = mounted
            .source_span(id)
            .ok_or(VisualInspectorError::NoSelection)?;
        let tag = mounted.tag(id).ok_or(VisualInspectorError::NoSelection)?;
        let name = name.trim();
        let mut entry = visual_property(name, literal)?;
        let name = canonical_property(tag, name);
        let tag = SmolStr::new(tag);
        let key = tree.key(id).map(SmolStr::new);
        entry.span = mounted.property_source(id, name).unwrap_or(span);
        let op = PatchOp::UpdateProps {
            target: NodeAddress::SourceSpan(span),
            props: vec![entry],
        };
        BlueprintDraft::from_mounted(mounted)
            .apply(tree, store, mounted, &SandboxPolicy::trusted(), [op])
            .map_err(VisualInspectorError::Patch)?;
        let diff = self
            .changes
            .entry((span.file_id, span.start))
            .or_insert_with(|| PropertyDiff {
                tag,
                key,
                ..Default::default()
            });
        diff.new_values.retain(|(property, _)| property != name);
        diff.new_values.push((name.into(), literal.trim().into()));
        self.layout_pending = true;
        self.describe(tree, store, mounted);
        Ok(())
    }

    /// Exports the revised KDL entries with the source node's file and byte offset.
    pub fn export_diff(&self) -> String {
        use std::fmt::Write as _;
        let mut diff = String::new();
        for (&(file, byte), node) in &self.changes {
            let _ = writeln!(diff, "// Source file {file}, byte {byte}");
            write_kdl_string(&mut diff, &node.tag);
            if let Some(key) = &node.key {
                diff.push_str(" id=");
                write_kdl_string(&mut diff, key);
            }
            for (name, literal) in &node.new_values {
                let _ = write!(diff, " {name}={literal}");
            }
            diff.push('\n');
        }
        diff
    }

    /// Routes only actions originating in the inspector. Pass other actions to the application.
    pub fn handle_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        action: &UiAction,
    ) -> Result<VisualAction, VisualInspectorError> {
        self.check_tree(tree)?;
        let UiAction::Trigger {
            source, action: id, ..
        } = action
        else {
            if let UiAction::SetPath { source, .. } = action
                && self.owns(tree, *source)
            {
                store.route_action(tree.id(), action.clone());
                return Ok(VisualAction::Handled);
            }
            return Ok(VisualAction::Forward);
        };
        if !self.owns(tree, *source) {
            return Ok(VisualAction::Forward);
        }
        match store.action_interner().resolve(*id) {
            Some("fret.visual.close") => return Ok(VisualAction::Close),
            Some("fret.visual.pick") => self.set_picking(tree, true)?,
            Some("fret.visual.snapshot") => self.write_snapshot(tree, store),
            Some("fret.visual.export") => self.set_visual(store, "export", self.export_diff()),
            Some("fret.visual.apply") => {
                let name = self.visual_text(store, "property").trim().to_owned();
                let literal = self.visual_text(store, "literal").to_owned();
                let report = match self.edit(tree, store, mounted, &name, &literal) {
                    Ok(()) => format!("Applied {name}"),
                    Err(error) => error.to_string(),
                };
                self.set_visual(store, "report", report);
            }
            Some("fret.visual.hover") => {
                self.toggle_preview(tree, store, mounted, PseudoState::HOVERED)
            }
            Some("fret.visual.active") => {
                self.toggle_preview(tree, store, mounted, PseudoState::ACTIVE)
            }
            Some("fret.visual.focus") => self.toggle_preview(
                tree,
                store,
                mounted,
                PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE,
            ),
            Some("fret.visual.reset") => {
                self.clear_preview(tree, store, mounted);
                self.describe(tree, store, mounted);
            }
            _ => return Ok(VisualAction::Forward),
        }
        Ok(VisualAction::Handled)
    }

    fn owns(&self, tree: &UiTree, id: NodeId) -> bool {
        std::iter::successors(Some(id), |&node| tree.parent(node)).any(|node| node == self.root())
    }

    fn describe(&self, tree: &UiTree, store: &mut DataStore, mounted: &MountedBlueprint) {
        let Some((id, node)) = self
            .selected
            .and_then(|id| Some((id, tree.semantic_node(id)?)))
        else {
            self.set_visual(store, "selection", "Pick a node");
            self.set_visual(store, "source", "");
            return;
        };
        self.set_visual(
            store,
            "selection",
            format!(
                "{:?} · {:?} {}",
                id,
                node.role,
                node.label.as_deref().unwrap_or_default()
            ),
        );
        let authored = self.visual_text(store, "property").trim();
        let span = mounted.property_source(id, authored).or(node.source_span);
        let location = span.map_or_else(|| "Rust node".to_owned(), format_span);
        self.set_visual(store, "source", location);
    }

    fn write_snapshot(&self, tree: &UiTree, store: &mut DataStore) {
        use std::fmt::Write as _;
        let snapshot = self.snapshot(tree);
        let mut text = format!(
            "{} semantic nodes, focus {:?}",
            snapshot.nodes.len(),
            snapshot.focused
        );
        if let Some(node) = snapshot
            .nodes
            .iter()
            .find(|node| Some(node.id) == self.selected)
        {
            let _ = write!(
                text,
                "\n{:?} · {:?} · {:?}",
                node.semantics.role, node.bounds, node.state
            );
        }
        for (_, key, value) in store.inspect_paths(DataStore::INSPECT_COLLECTION_LIMIT) {
            let preview =
                value.map_or_else(|| "[redacted]".to_owned(), |value| visual_value(value, 0));
            let _ = write!(text, "\n{key} = {preview}");
        }
        self.set_visual(store, "report", text);
    }

    fn toggle_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
        flag: PseudoState,
    ) {
        if let Some(id) = self.selected.filter(|&id| tree.kind(id).is_some()) {
            let mut state = self
                .forced
                .filter(|(node, _)| *node == id)
                .map_or(tree.pseudo_state(id), |(_, state)| state);
            state.set(flag, !state.contains(flag));
            if mounted.force_pseudo(tree, store, id, Some(state)) {
                self.forced = Some((id, state));
                self.describe(tree, store, mounted);
            }
        }
    }

    fn clear_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &mut MountedBlueprint,
    ) {
        if let Some((id, _)) = self.forced.take()
            && tree.kind(id).is_some()
        {
            let _ = mounted.force_pseudo(tree, store, id, None);
        }
    }
}

fn format_span(
    SourceSpan {
        file_id,
        start,
        len,
    }: SourceSpan,
) -> String {
    format!(
        "Source {file_id} · bytes {start}–{}",
        start.saturating_add(len)
    )
}

fn visual_value(value: &Value, depth: u8) -> String {
    let limit = DataStore::INSPECT_COLLECTION_LIMIT;
    match value {
        Value::List(items) if depth < 2 => items
            .iter()
            .take(limit)
            .map(|item| visual_value(item, depth + 1))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(fields) if depth < 2 => fields
            .iter()
            .take(limit)
            .map(|(name, item)| format!("{name}: {}", visual_value(item, depth + 1)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::List(items) => format!("{} items", items.len()),
        Value::Object(fields) => format!("{} fields", fields.len()),
        Value::Str(text) => text.chars().take(160).collect(),
        _ => display(value).to_string(),
    }
}

fn debug_semantics() -> SemanticsNode {
    SemanticsNode::default().with(|node| {
        node.flags = SemanticsFlags::DEBUG_OVERLAY;
    })
}

fn visual_layer(root: NodeId) -> Layer {
    Layer::new(root, LayerKind::Persistent)
}

fn write_kdl_string(out: &mut String, text: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control()
                || matches!(ch, '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(ch));
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn visual_property(name: &str, literal: &str) -> Result<BlueprintEntry, VisualInspectorError> {
    if matches!(name, "" | "id" | "key")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-' || byte.is_ascii_digit())
        || literal.contains(KDL_NEWLINES)
    {
        return Err(VisualInspectorError::Property);
    }
    let literal = literal.trim();
    let source = format!("template \"Edit\" {{ box {name}={literal}; }}");
    let document = parse_blueprint(&source)?;
    let [template] = document.declarations.as_slice() else {
        return Err(VisualInspectorError::Property);
    };
    let [node] = template.children.as_slice() else {
        return Err(VisualInspectorError::Property);
    };
    let [entry] = node.entries.as_ref() else {
        return Err(VisualInspectorError::Property);
    };
    if entry.name.as_deref() != Some(name)
        || entry.span.len != name.len() + 1 + literal.len()
        || !node.children.is_empty()
        || !matches!(entry.value, PropExpr::Literal(_))
    {
        return Err(VisualInspectorError::Property);
    }
    Ok(entry.clone())
}
