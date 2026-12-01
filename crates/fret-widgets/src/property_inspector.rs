//! Reflection-driven property editors.

use crate::edit_history::{EditHistory, TransactionCoalescer};
use crate::primitives::{
    DragNumber, Dropdown, MenuItem, NumberFormat, NumberRange, Primitive, Widgets,
};
use fret_core::{
    ActionId, CommitPolicy, EditMode, EditPhase, InputEvent, InputResponse, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerId, PseudoState, TreeError, UiAction, UiTree,
    WriteBinding,
    input::{CursorIcon, PointerCapture},
    layout::{Display, EdgeInsets, FlexDirection, Length},
    semantics::{SemanticsFlags, SemanticsNode, SemanticsRole},
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, FieldMeta, MountId, PathOrigin, UiBlueprint, UiReflect,
    UiSchema, UiValue as Value, parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint, patch_blueprint},
    reflect::map_entry_path,
};
use smol_str::{SmolStr, format_smolstr};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
    fmt::{self, Write as _},
    sync::atomic::{AtomicU64, Ordering},
};
use thiserror::Error;

static NEXT_INSPECTOR: AtomicU64 = AtomicU64::new(1);
const LABEL_WIDTH: &str = "label_width";
const DEFAULT_LABEL_WIDTH: f64 = 112.0;
const ROWS: &str = "FretInspectorRows";
const PROPERTY_SKIN: &str = r#"
template PropertyRow {
    box part=property-row align-items=start gap=6 {
        slot label
        slot control
    }
}
"#;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InspectorError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error("inspector field `{0}` must use a host source path")]
    NonHostPath(SmolStr),
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error("PropertyRow must project one label and one control slot")]
    Skin,
    #[error("the inspector's target count changed")]
    SelectionChanged,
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
    /// The selection handled this action. Use the inspector's grouped history for Undo.
    BatchApplied(UiAction),
}

/// The model objects of one selection, borrowed only while mounting, refreshing, or editing.
/// Keep the same ordered selection while reusing an inspector and its history.
pub struct InspectTargets<'a> {
    objects: &'a mut [&'a mut dyn UiReflect],
}

impl<'a> InspectTargets<'a> {
    pub fn new(objects: &'a mut [&'a mut dyn UiReflect]) -> Self {
        Self { objects }
    }
}

impl fmt::Debug for InspectTargets<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InspectTargets")
            .field("len", &self.objects.len())
            .finish()
    }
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

#[derive(Debug)]
struct Selection {
    mount: MountedBlueprint,
    skin: UiBlueprint,
    schema: Cow<'static, UiSchema>,
    count: usize,
    history: EditHistory<FieldCommand>,
    collections: HashMap<SmolStr, CollectionKind>,
    label_width: PathId,
    divider: NodeId,
    resize: Option<(PointerId, f64)>,
    parts: Vec<[NodeId; 2]>,
    rows: Vec<Row>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollectionKind {
    Optional,
    List,
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    meta: FieldMeta,
    presence: bool,
}

impl Row {
    fn key(&self) -> SmolStr {
        if self.presence {
            format_smolstr!("{}?", self.meta.path)
        } else {
            self.meta.path.clone()
        }
    }

    fn id(&self) -> String {
        let prefix = if self.presence { 'p' } else { 'v' };
        let mut id = String::with_capacity(1 + self.meta.path.len() * 2);
        id.push(prefix);
        for byte in self.meta.path.bytes() {
            let _ = write!(id, "{byte:02x}");
        }
        id
    }
}

#[derive(Debug)]
struct FieldCommand {
    target: usize,
    path: SmolStr,
    axis: Option<usize>,
    before: Value,
    after: Value,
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
    presence: bool,
    batch: TransactionCoalescer<NodeId, Vec<Value>>,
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
    /// Retires editors and their theme subscriptions with the inspector root.
    pub fn close(self, tree: &mut UiTree, widgets: &mut Widgets) {
        let _ = widgets.remove(tree, self.root);
    }

    /// Mounts a property editor for the compatible fields shared by an ordered selection.
    pub fn from_targets(
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &InspectTargets<'_>,
    ) -> Result<Self, InspectorError> {
        Self::from_targets_with_skin(
            tree,
            store,
            widgets,
            targets,
            parse_blueprint(PROPERTY_SKIN)?,
        )
    }

    /// Uses a `.fret` `PropertyRow` template that projects the named `label` and `control` slots.
    /// The label slot receives the shared `label_width` from this inspector's local state.
    pub fn from_targets_with_skin(
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &InspectTargets<'_>,
        skin: UiBlueprint,
    ) -> Result<Self, InspectorError> {
        if !widgets.owns_tree(tree) {
            return Err(TreeError::ForeignTree.into());
        }
        let schema = shared_schema(targets);
        let (rows, collections) = selection_rows(&schema, targets);
        let namespace = MountId(format_smolstr!(
            "inspector.{}",
            NEXT_INSPECTOR.fetch_add(1, Ordering::Relaxed)
        ));
        let mut mount = mount_blueprint(
            tree,
            store,
            selection_source(&skin, &rows)?,
            ROWS,
            Some(namespace),
        )?;
        let root = mount.root();
        let setup = (|| {
            let label_width = local_path(store, &mount, LABEL_WIDTH)?;
            let divider = mount
                .host_slot("inspector-divider")
                .ok_or(InspectorError::Skin)?;
            let mut semantics = SemanticsNode::default();
            semantics.role = SemanticsRole::Splitter;
            semantics.label = Some("Property label width".into());
            tree.node_mut(divider)?.set_semantics(Some(semantics))?;
            tree.node_mut(divider)?.edit_style(|style| {
                style.hit_slop = EdgeInsets {
                    start: Length::Px(3.0),
                    end: Length::Px(3.0),
                    ..Default::default()
                }
            })?;
            tree.node_mut(divider)?
                .set_cursor(Some(CursorIcon::ColResize))?;
            Ok::<_, InspectorError>((label_width, divider))
        })();
        let (label_width, divider) = match setup {
            Ok(parts) => parts,
            Err(error) => {
                mount.unmount(tree, store);
                return Err(error);
            }
        };
        let mut inspector = Self {
            root,
            field_nodes: Vec::with_capacity(rows.len()),
            categories: HashMap::new(),
            category_action: store
                .action_interner_mut()
                .intern("fret.inspector.category"),
            fields: Vec::with_capacity(rows.len()),
            editors: HashMap::new(),
            selection: Some(Selection {
                mount,
                skin,
                schema,
                count: targets.objects.len(),
                history: EditHistory::default(),
                collections,
                label_width,
                divider,
                resize: None,
                parts: Vec::new(),
                rows: Vec::new(),
            }),
        };
        if let Err(error) = inspector.attach_rows(tree, store, widgets, targets, rows) {
            if let Some(selection) = &mut inspector.selection {
                selection.mount.unmount(tree, store);
            }
            widgets.prune(tree);
            return Err(error);
        }
        Ok(inspector)
    }

    fn attach_rows(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &InspectTargets<'_>,
        rows: Vec<Row>,
    ) -> Result<(), InspectorError> {
        let selection = self
            .selection
            .as_ref()
            .ok_or(InspectorError::SelectionChanged)?;
        let mut nodes = HashMap::new();
        let mut pending = tree.children(self.root).to_vec();
        while let Some(node) = pending.pop() {
            pending.extend_from_slice(tree.children(node));
            if let Some(key) = tree.key(node) {
                nodes.entry(SmolStr::new(key)).or_insert(node);
            }
        }
        let sources = rows
            .iter()
            .map(|row| {
                let id = row.id();
                let get = |prefix| {
                    nodes
                        .get(&format_smolstr!("{prefix}-{id}"))
                        .copied()
                        .ok_or(InspectorError::Skin)
                };
                let path = local_path(store, &selection.mount, &format_smolstr!("field_{id}"))?;
                let axes = component_labels(&row.meta.kind).map_or(0, |(labels, _)| labels.len());
                let axis_paths = (0..axes)
                    .map(|axis| {
                        local_path(
                            store,
                            &selection.mount,
                            &format_smolstr!("field_{id}_{axis}"),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((
                    get("row")?,
                    get("label")?,
                    get("control")?,
                    path,
                    axis_paths,
                ))
            })
            .collect::<Result<Vec<_>, InspectorError>>()?;
        let selection = self
            .selection
            .as_mut()
            .ok_or(InspectorError::SelectionChanged)?;
        let mut retained: HashMap<_, _> = selection
            .rows
            .drain(..)
            .map(|row| row.key())
            .zip(selection.parts.drain(..).zip(self.fields.drain(..)))
            .collect();
        self.field_nodes.clear();
        self.editors.clear();
        let mut parts = Vec::with_capacity(rows.len());
        for (row, (slot, label_slot, control_slot, path, axis_paths)) in rows.iter().zip(sources) {
            let key = row.key();
            let values = target_values(targets, &row.meta.path, row.presence);
            if let Some(([label, body], mut field)) = retained.remove(&key) {
                if tree.parent(label) == Some(label_slot)
                    && tree.parent(body) == Some(control_slot)
                    && field.path == path
                    && field.axis_paths == axis_paths
                    && field.meta == row.meta
                {
                    field.publish_selection(tree, store, widgets, &values, None);
                    parts.push([label, body]);
                    self.push_field(key, slot, field);
                    continue;
                }
                let _ = tree.remove_subtree(label);
                let _ = widgets.remove(tree, body);
            }
            let label = spawn_node(tree, label_slot, NodeKind::Text(field_label(&row.meta)))?;
            let body = tree.spawn_child(
                control_slot,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.flex_grow = 1.0;
                    style.gap = Length::Px(4.0);
                }),
            )?;
            let initial = values.first().unwrap_or(&Value::Null);
            let mut field =
                Field::spawn(tree, widgets, body, &row.meta, (path, axis_paths), initial)?;
            field.presence = row.presence;
            label_control(tree, slot, label, row.meta.tooltip.as_ref())?;
            field.label_editors(tree, label)?;
            field.publish_selection(tree, store, widgets, &values, None);
            parts.push([label, body]);
            self.push_field(key, slot, field);
        }
        for ([label, body], _) in retained.into_values() {
            let _ = tree.remove_subtree(label);
            let _ = widgets.remove(tree, body);
        }
        widgets.prune(tree);
        if let Some(selection) = &mut self.selection {
            selection.parts = parts;
            selection.rows = rows;
        }
        Ok(())
    }

    /// Returns the store path for the specified row. Selection rows use mount-local paths.
    pub fn field_path(&self, name: &str) -> Option<PathId> {
        self.field(name).map(|field| field.path)
    }

    pub fn axis_path(&self, name: &str, axis: usize) -> Option<PathId> {
        let field = self.field(name)?;
        field.editors.get(axis).map(|_| field.editor_path(axis))
    }

    fn field(&self, name: &str) -> Option<&Field> {
        self.field_nodes
            .iter()
            .position(|(key, _)| key == name)
            .map(|index| &self.fields[index])
    }

    pub fn label_divider(&self) -> Option<NodeId> {
        self.selection.as_ref().map(|selection| selection.divider)
    }

    pub fn label_width_path(&self) -> Option<PathId> {
        self.selection
            .as_ref()
            .map(|selection| selection.label_width)
    }

    /// Closes this inspector and releases any mount-owned local paths immediately.
    pub fn close_with_store(
        mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
    ) {
        if let Some(selection) = &mut self.selection {
            selection.mount.unmount(tree, store);
            widgets.prune(tree);
        } else {
            self.close(tree, widgets);
        }
    }

    /// Returns field and axis consensus for the current ordered selection.
    pub fn consensus(
        &self,
        targets: &InspectTargets<'_>,
        name: &str,
        axis: Option<usize>,
    ) -> Option<Consensus> {
        self.check_selection(targets).ok()?;
        let field = self.field(name)?;
        if axis.is_some_and(|axis| {
            axis >= component_labels(&field.meta.kind).map_or(1, |(labels, _)| labels.len())
        }) {
            return None;
        }
        let values = target_values(targets, &field.meta.path, field.presence);
        Some(agreement(values.iter().map(|value| {
            axis.map_or_else(|| value.clone(), |axis| field.editor_value(axis, value))
        })))
    }

    pub fn undo_len(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.history.undo_len())
    }

    pub fn redo_len(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(0, |selection| selection.history.redo_len())
    }

    pub fn set_history_capacity(&mut self, capacity: usize) {
        if let Some(selection) = &mut self.selection {
            selection.history.set_capacity(capacity);
        }
    }

    pub fn clear_history(&mut self) {
        if let Some(selection) = &mut self.selection {
            selection.history.clear();
        }
    }

    fn check_selection(&self, targets: &InspectTargets<'_>) -> Result<(), InspectorError> {
        if self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.count == targets.objects.len())
        {
            Ok(())
        } else {
            Err(InspectorError::SelectionChanged)
        }
    }

    /// Handles divider capture after normal widget dispatch, without competing with field scrubs.
    pub fn resize_labels(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<bool, BlueprintError> {
        let Some(selection) = &mut self.selection else {
            return Ok(false);
        };
        if selection.mount.tree_id() != tree.id() {
            return Ok(false);
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            ..
        } = *event
            && response.target == Some(selection.divider)
            && selection.resize.is_none()
            && tree.capture_pointer(PointerCapture {
                id,
                button: PointerButton::Primary,
                target: selection.divider,
                pointer_lock: false,
                cancel_on_escape: true,
            })
        {
            selection.resize = Some((
                id,
                store
                    .get(selection.label_width)
                    .and_then(Value::as_f64)
                    .unwrap_or(DEFAULT_LABEL_WIDTH),
            ));
            response.consumed = true;
            return Ok(true);
        }
        let Some((pointer, original)) = selection.resize else {
            return Ok(false);
        };
        let width = if !tree
            .pointer_capture(pointer)
            .is_some_and(|capture| capture.target == selection.divider)
        {
            selection.resize = None;
            if matches!(*event, InputEvent::PointerUp { id, button: PointerButton::Primary, .. } if id == pointer)
            {
                return Ok(true);
            }
            original
        } else if let InputEvent::PointerMove {
            id,
            delta: [delta, _],
            ..
        } = *event
            && id == pointer
            && delta.is_finite()
        {
            let current = store
                .get(selection.label_width)
                .and_then(Value::as_f64)
                .unwrap_or(original);
            let delta = if tree.root_direction().is_rtl() {
                -delta
            } else {
                delta
            };
            (current + f64::from(delta)).clamp(48.0, 640.0)
        } else {
            return Ok(false);
        };
        if store.set(selection.label_width, Value::F64(width)) {
            selection.mount.flush(tree, store)?;
        }
        response.consumed = true;
        Ok(true)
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

    /// Refreshes reflected values and reconciles rows when a collection changes shape.
    pub fn refresh_targets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &InspectTargets<'_>,
    ) -> Result<(), InspectorError> {
        self.check_selection(targets)?;
        let selection = self
            .selection
            .as_mut()
            .ok_or(InspectorError::SelectionChanged)?;
        let (rows, collections) = selection_rows(&selection.schema, targets);
        if selection.rows != rows {
            if self
                .fields
                .iter()
                .any(|field| field.batch.owner().is_some())
            {
                return Ok(());
            }
            let source = selection_source(&selection.skin, &rows)?;
            patch_blueprint(tree, store, &mut selection.mount, source)?;
            selection.collections = collections;
            self.attach_rows(tree, store, widgets, targets, rows)?;
        } else {
            selection.collections = collections;
            for field in &mut self.fields {
                if field
                    .batch
                    .owner()
                    .is_some_and(|owner| !widgets.has_number_draft(*owner))
                {
                    continue;
                }
                let values = target_values(targets, &field.meta.path, field.presence);
                field.publish_selection(tree, store, widgets, &values, None);
            }
        }
        selection_flush(&mut self.selection, tree, store)?;
        Ok(())
    }

    /// Applies queued widget actions to the selection and records each terminal edit as one group.
    pub fn drain_target_actions(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
        response: &mut InputResponse,
        mut emit: impl FnMut(InspectorAction),
    ) -> Result<(), InspectorError> {
        self.check_selection(targets)?;
        while !tree.pending_actions().is_empty() {
            let actions: Vec<_> = tree.drain_actions().collect();
            for action in actions {
                if let Some(action) =
                    self.handle_target_action(tree, store, widgets, targets, action)?
                {
                    emit(action);
                }
            }
        }
        selection_flush(&mut self.selection, tree, store)?;
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
        Ok(())
    }

    fn handle_target_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
        action: UiAction,
    ) -> Result<Option<InspectorAction>, InspectorError> {
        let UiAction::SetPath {
            source,
            path,
            ref mode,
            phase,
            ..
        } = action
        else {
            return Ok(Some(InspectorAction::Forward(action)));
        };
        let Some(&(index, axis)) = self.editors.get(&source) else {
            let internal = self.selection.as_ref().is_some_and(|selection| {
                store.resolve_path(path).is_some_and(|name| {
                    name.strip_prefix(selection.mount.namespace().0.as_str())
                        .is_some_and(|suffix| suffix.starts_with('.'))
                })
            });
            return Ok((!internal).then_some(InspectorAction::Forward(action)));
        };
        let field = &mut self.fields[index];
        if path != field.editor_path(axis) || field.meta.read_only {
            return Ok(None);
        }
        if field.presence {
            if let (EditPhase::Commit, EditMode::Absolute(Value::Bool(present))) = (phase, mode) {
                let name = field.meta.path.clone();
                let edited = self.edit_collection(
                    tree,
                    store,
                    widgets,
                    targets,
                    &name,
                    CollectionEdit::SetPresent(*present),
                )?;
                return Ok(edited.then_some(InspectorAction::BatchApplied(action)));
            }
            return Ok(None);
        }
        let Some((values, commands)) = field.edit_selection(targets, source, axis, phase, mode)
        else {
            return Ok(None);
        };
        if phase != EditPhase::Begin {
            let preview = match (phase, mode) {
                (EditPhase::Live, EditMode::Absolute(requested)) => Some(requested),
                _ => None,
            };
            field.publish_selection(tree, store, widgets, &values, Some((source, preview)));
        }
        if let Some(selection) = &mut self.selection {
            selection.history.push(commands);
        }
        Ok(Some(InspectorAction::BatchApplied(action)))
    }

    /// Applies one structural operation to every target and records its before/after snapshots.
    pub fn edit_collection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
        path: &str,
        edit: CollectionEdit,
    ) -> Result<bool, InspectorError> {
        self.check_selection(targets)?;
        let selection = self
            .selection
            .as_mut()
            .ok_or(InspectorError::SelectionChanged)?;
        let kind = match edit {
            CollectionEdit::SetPresent(_) => CollectionKind::Optional,
            _ => CollectionKind::List,
        };
        if selection.collections.get(path) != Some(&kind)
            || self
                .fields
                .iter()
                .any(|field| field.batch.owner().is_some())
        {
            return Ok(false);
        }
        let before = targets
            .objects
            .iter()
            .map(|object| match kind {
                CollectionKind::Optional if !object.is_present(path) => Some(Value::Null),
                CollectionKind::List => object
                    .get_field(path)
                    .filter(|value| value.as_list().is_some()),
                CollectionKind::Optional => object.get_field(path),
            })
            .collect::<Option<Vec<_>>>();
        let Some(before) = before else {
            return Ok(false);
        };
        let mut commands = Vec::new();
        for (index, value) in before.into_iter().enumerate() {
            let object = &mut targets.objects[index];
            let accepted = match edit {
                CollectionEdit::SetPresent(present) => {
                    object.is_present(path) == present || object.set_present(path, present)
                }
                CollectionEdit::ListPushDefault => object.list_push_default(path),
                CollectionEdit::ListRemove(item) => object.list_remove(path, item),
                CollectionEdit::ListMove { from, to } => object.list_move(path, from, to),
            };
            if !accepted {
                apply_history(targets, &commands, false);
                return Ok(false);
            }
            let after = object.get_field(path).unwrap_or_default();
            if value != after {
                commands.push(FieldCommand {
                    target: index,
                    path: path.into(),
                    axis: None,
                    before: value,
                    after,
                });
            }
        }
        let edited = !commands.is_empty();
        selection.history.push(commands);
        self.refresh_targets(tree, store, widgets, targets)?;
        Ok(edited)
    }

    pub fn undo_targets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
    ) -> Result<bool, InspectorError> {
        self.play_history(tree, store, widgets, targets, false)
    }

    pub fn redo_targets(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
    ) -> Result<bool, InspectorError> {
        self.play_history(tree, store, widgets, targets, true)
    }

    fn play_history(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &mut InspectTargets<'_>,
        redo: bool,
    ) -> Result<bool, InspectorError> {
        self.check_selection(targets)?;
        if self
            .fields
            .iter()
            .any(|field| field.batch.owner().is_some())
        {
            return Ok(false);
        }
        let history = &mut self
            .selection
            .as_mut()
            .ok_or(InspectorError::SelectionChanged)?
            .history;
        let applied = if redo {
            history.redo(|commands| apply_history(targets, commands, true))
        } else {
            history.undo(|commands| apply_history(targets, commands, false))
        };
        if applied {
            self.refresh_targets(tree, store, widgets, targets)?;
        }
        Ok(applied)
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
            let node = tree.spawn_child(
                row,
                NodeKind::Text(display(value)),
                NodeStyle::default().with(|style| style.focusable = true),
            )?;
            tree.set_pseudo_state(node, PseudoState::READ_ONLY, true);
            tree.set_text_selectable(node, true);
            editors.push(node);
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
            presence: false,
            batch: TransactionCoalescer::default(),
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

    fn edit_selection(
        &mut self,
        targets: &mut InspectTargets<'_>,
        source: NodeId,
        axis: usize,
        phase: EditPhase,
        mode: &EditMode,
    ) -> Option<(Vec<Value>, Vec<FieldCommand>)> {
        if self.batch.owner().is_some_and(|&owner| owner != source) {
            return None;
        }
        let path = &self.meta.path;
        let current = target_values(targets, path, false);
        if phase == EditPhase::Begin {
            return self
                .batch
                .begin(source, current)
                .then(|| (Vec::new(), Vec::new()));
        }
        let edit = self.batch.get(&source);
        let before = edit.map_or(current.as_slice(), |edit| edit.before.as_slice());
        let next = |(index, value): (usize, &Value)| {
            let baseline = &before[index];
            match (phase, mode) {
                (EditPhase::Cancel, _) => {
                    let last = edit?
                        .latest
                        .as_ref()
                        .map_or(baseline, |latest| &latest[index]);
                    self.rollback(axis, value, baseline, last)
                }
                (_, EditMode::Absolute(requested)) => {
                    edited_value(&self.meta.kind, value, axis, requested.clone())
                }
                (_, EditMode::RelativeDelta(_)) => {
                    edit?;
                    let requested = mode.apply_to(&self.editor_value(axis, baseline))?;
                    edited_value(&self.meta.kind, value, axis, requested)
                }
            }
        };
        let desired = current
            .iter()
            .enumerate()
            .map(next)
            .collect::<Option<Vec<_>>>();
        let accepted = desired
            .as_ref()
            .is_some_and(|desired| write_values(targets, path, &current, desired));
        let values = target_values(targets, path, false);
        if phase == EditPhase::Live {
            if accepted {
                self.batch.live(&source, values.clone());
            }
            return Some((values, Vec::new()));
        }
        let edit = self.batch.finish(&source);
        let commands = if phase == EditPhase::Commit && (accepted || edit.is_some()) {
            let baseline = edit.map_or(current, |edit| edit.before);
            let component = component_labels(&self.meta.kind).map(|_| axis);
            baseline
                .iter()
                .zip(&values)
                .enumerate()
                .filter_map(|(target, (old, new))| {
                    let before = self.editor_value(axis, old);
                    let after = self.editor_value(axis, new);
                    (before != after).then(|| FieldCommand {
                        target,
                        path: path.clone(),
                        axis: component,
                        before,
                        after,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        Some((values, commands))
    }

    fn publish_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        values: &[Value],
        echo: Option<(NodeId, Option<&Value>)>,
    ) {
        let whole = agreement(values.iter().cloned()).display();
        let _ = store.set(self.path, whole.clone());
        if let Some(swatch) = self.swatch {
            let background = match whole {
                Value::Color(color) => color,
                _ => Default::default(),
            };
            let _ = tree
                .node_mut(swatch)
                .and_then(|mut node| node.set_background(background));
        }
        if self.meta.read_only {
            self.show(tree, widgets, &whole, None);
        } else {
            for (axis, &editor) in self.editors.iter().enumerate() {
                let project = |value: &Value| self.editor_value(axis, value);
                let changed = self.published.len() != values.len()
                    || self
                        .published
                        .iter()
                        .zip(values)
                        .any(|(old, new)| project(old) != project(new));
                let own_action = echo.filter(|(source, _)| *source == editor);
                if !changed && own_action.is_none() {
                    continue;
                }
                let value = agreement(values.iter().map(project)).display();
                let _ = store.set(self.editor_path(axis), value.clone());
                if let Some((_, Some(requested))) = own_action
                    && widgets.acknowledge_number_preview(tree, editor, requested, &value)
                {
                    continue;
                }
                let _ = widgets.set_value(tree, editor, value);
            }
        }
        self.published.clear();
        self.published.extend_from_slice(values);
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
        let numeric = self.editors.len() > 1
            || matches!(
                self.meta.kind,
                FieldKind::Float { .. } | FieldKind::Int { .. }
            );
        if !numeric || current == last {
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

    fn editor_value(&self, axis: usize, value: &Value) -> Value {
        if component_labels(&self.meta.kind).is_some() {
            component_value(value, axis).unwrap_or_default()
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

fn shared_schema(targets: &InspectTargets<'_>) -> Cow<'static, UiSchema> {
    let mut schemas = targets.objects.iter().map(|object| object.schema());
    let Some(mut shared) = schemas.next() else {
        return Cow::Owned(UiSchema {
            type_name: "Properties".into(),
            fields: Vec::new(),
        });
    };
    for schema in schemas {
        if schema == shared {
            continue;
        }
        shared.to_mut().fields.retain_mut(|field| {
            if let Some(other) = schema
                .fields
                .iter()
                .find(|other| other.path == field.path && other.kind == field.kind)
            {
                field.read_only |= other.read_only;
                true
            } else {
                false
            }
        });
    }
    shared
}

fn selection_rows(
    schema: &UiSchema,
    targets: &InspectTargets<'_>,
) -> (Vec<Row>, HashMap<SmolStr, CollectionKind>) {
    let mut rows = SelectionRows {
        targets,
        fields: Vec::new(),
        collections: HashMap::new(),
    };
    for field in &schema.fields {
        rows.visit(field);
    }
    (rows.fields, rows.collections)
}

struct SelectionRows<'a, 'targets> {
    targets: &'a InspectTargets<'targets>,
    fields: Vec<Row>,
    collections: HashMap<SmolStr, CollectionKind>,
}

impl SelectionRows<'_, '_> {
    fn visit(&mut self, field: &FieldMeta) {
        match &field.kind {
            FieldKind::Record(schema) => {
                for child in &schema.fields {
                    let mut child = child.clone();
                    child.path = format_smolstr!("{}.{}", field.path, child.path);
                    child.read_only |= field.read_only;
                    self.visit(&child);
                }
            }
            FieldKind::Optional(kind) => {
                self.collection(field, CollectionKind::Optional);
                let mut toggle = field.clone();
                toggle.kind = FieldKind::Bool;
                toggle.label = format_smolstr!("{} present", field.label);
                self.fields.push(Row {
                    meta: toggle,
                    presence: true,
                });
                if self
                    .targets
                    .objects
                    .iter()
                    .all(|object| object.is_present(&field.path))
                {
                    self.child(field, kind, field.path.clone(), field.label.clone());
                }
            }
            FieldKind::List(kind) => {
                self.collection(field, CollectionKind::List);
                let len = self
                    .targets
                    .objects
                    .iter()
                    .map(|object| object.list_len(&field.path).unwrap_or_default())
                    .min()
                    .unwrap_or_default();
                for index in 0..len {
                    self.child(
                        field,
                        kind,
                        format_smolstr!("{}[{index}]", field.path),
                        format_smolstr!("{} [{index}]", field.label),
                    );
                }
            }
            FieldKind::Map { value, .. } => {
                let mut keys = self.targets.objects.iter().map(|object| {
                    object
                        .map_keys(&field.path)
                        .unwrap_or_default()
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                });
                let mut common = keys.next().unwrap_or_default();
                for keys in keys {
                    common.retain(|key| keys.contains(key));
                }
                for key in common {
                    self.child(
                        field,
                        value,
                        map_entry_path(&field.path, &key),
                        format_smolstr!("{} [{key}]", field.label),
                    );
                }
            }
            _ => self.fields.push(Row {
                meta: field.clone(),
                presence: false,
            }),
        }
    }

    fn collection(&mut self, field: &FieldMeta, kind: CollectionKind) {
        if !field.read_only {
            self.collections.insert(field.path.clone(), kind);
        }
    }

    fn child(&mut self, field: &FieldMeta, kind: &FieldKind, path: SmolStr, label: SmolStr) {
        let mut child = field.clone();
        child.kind = kind.clone();
        child.path = path;
        child.label = label;
        self.visit(&child);
    }
}

fn selection_source(skin: &UiBlueprint, rows: &[Row]) -> Result<UiBlueprint, BlueprintError> {
    let mut source = format!("state {LABEL_WIDTH} {DEFAULT_LABEL_WIDTH:.1}\n");
    for row in rows {
        let id = row.id();
        let _ = writeln!(source, "state field_{id} #null");
        if let Some((labels, _)) = component_labels(&row.meta.kind) {
            for axis in 0..labels.len() {
                let _ = writeln!(source, "state field_{id}_{axis} #null");
            }
        }
    }
    let _ = writeln!(source, "template {ROWS} {{");
    source.push_str(
        r##"
        box flex-direction=column gap=4 {
            box {
                box width="{label_width}" flex-shrink=0 height=10
                host_slot id=inspector-divider width=1 height=10 background="#687080"
            }
    "##,
    );
    for row in rows {
        let id = row.id();
        let _ = writeln!(
            source,
            r#"
            host_slot id=row-{id} {{
                use PropertyRow {{
                    slot label {{ host_slot id=label-{id} width="{{label_width}}" flex-shrink=0; }}
                    slot control {{ host_slot id=control-{id} flex-grow=1; }}
                }}
            }}
        "#
        );
    }
    source.push_str("}\n}\n");
    let generated = parse_blueprint(&source)?;
    let mut source = skin.clone();
    source.declarations.extend(generated.declarations);
    Ok(source)
}

fn local_path(
    store: &DataStore,
    mount: &MountedBlueprint,
    name: &str,
) -> Result<PathId, InspectorError> {
    store
        .find_path(&mount.namespace().qualify(name))
        .filter(|&path| store.origin(path) == Some(PathOrigin::Local))
        .ok_or(InspectorError::Skin)
}

fn selection_flush(
    selection: &mut Option<Selection>,
    tree: &mut UiTree,
    store: &mut DataStore,
) -> Result<(), BlueprintError> {
    if let Some(selection) = selection {
        selection.mount.flush(tree, store)?;
    }
    Ok(())
}

fn target_values(targets: &InspectTargets<'_>, path: &str, presence: bool) -> Vec<Value> {
    targets
        .objects
        .iter()
        .map(|object| {
            if presence {
                Value::Bool(object.is_present(path))
            } else {
                object.get_field(path).unwrap_or_default()
            }
        })
        .collect()
}

fn agreement(mut values: impl Iterator<Item = Value>) -> Consensus {
    let first = values.next().unwrap_or_default();
    if values.all(|value| value == first) {
        Consensus::Same(first)
    } else {
        Consensus::Mixed
    }
}

fn write_values(
    targets: &mut InspectTargets<'_>,
    path: &str,
    before: &[Value],
    after: &[Value],
) -> bool {
    for (index, (before_value, after_value)) in before.iter().zip(after).enumerate() {
        if before_value != after_value
            && !targets.objects[index].set_field(path, after_value.clone())
        {
            for (target, value) in before[..index].iter().enumerate().rev() {
                if value != &after[target] {
                    targets.objects[target].set_field(path, value.clone());
                }
            }
            return false;
        }
    }
    true
}

fn apply_history(targets: &mut InspectTargets<'_>, commands: &[FieldCommand], redo: bool) -> bool {
    let mut applied = Vec::with_capacity(commands.len());
    let order = (0..commands.len()).map(|index| {
        if redo {
            index
        } else {
            commands.len() - 1 - index
        }
    });
    for index in order {
        let command = &commands[index];
        let object = &mut targets.objects[command.target];
        let current = object.get_field(&command.path).unwrap_or_default();
        let value = if redo {
            &command.after
        } else {
            &command.before
        };
        let value = if let Some(axis) = command.axis {
            value
                .as_f64()
                .and_then(|value| replace_component(&current, axis, value as f32))
        } else {
            Some(value.clone())
        };
        if value
            .is_some_and(|value| value == current || replay_field(*object, &command.path, value))
        {
            applied.push((command, current));
        } else {
            for (command, value) in applied.into_iter().rev() {
                replay_field(targets.objects[command.target], &command.path, value);
            }
            return false;
        }
    }
    true
}

fn replay_field(object: &mut dyn UiReflect, path: &str, value: Value) -> bool {
    let unset = matches!(value, Value::Null);
    object.set_field(path, value) || (unset && object.set_present(path, false))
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

fn component_value(value: &Value, axis: usize) -> Option<Value> {
    let number = match value {
        Value::Vec2(values) => *values.get(axis)?,
        Value::Vec3(values) => *values.get(axis)?,
        Value::Vec4(values) => *values.get(axis)?,
        Value::Color(color) => *color.to_array().get(axis)?,
        _ => return None,
    };
    Some(Value::F64(f64::from(number)))
}

fn replace_component(current: &Value, axis: usize, value: f32) -> Option<Value> {
    let mut result = current.clone();
    match &mut result {
        Value::Vec2(values) => *values.get_mut(axis)? = value,
        Value::Vec3(values) => *values.get_mut(axis)? = value,
        Value::Vec4(values) => *values.get_mut(axis)? = value,
        Value::Color(color) => {
            let channel = [&mut color.r, &mut color.g, &mut color.b, &mut color.a]
                .into_iter()
                .nth(axis)?;
            *channel = value;
        }
        _ => return None,
    }
    Some(result)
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
            let value = value as f32;
            let value = if matches!(kind, FieldKind::Color) {
                value.clamp(0.0, 1.0)
            } else {
                value
            };
            replace_component(current, axis, value)?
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
            meta,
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
