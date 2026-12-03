use std::{fmt, iter::successors, ops::Range, sync::Arc, time::Duration};

use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, NavDirection, NodeId, NodeKind, NodeStyle,
    PointerFilter, PointerId, PseudoState, SeatId, TransactionId, UiAction, UiTree,
    behaviors::{Interaction, LogicalFocusRow, RowKey, SelectionMode, SelectionModel, SelectionOp},
    input::{
        ControlKeys, DragKindId, DragPayload, DragPreview, DropTarget, DropZone, DropZones,
        PointerButton,
    },
    layout::{Length, Overflow, OverflowAnchor, Position},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, GuardedRowAction, PathId, SandboxTags, SlotToken, UiValue, ValueKind,
    VirtualRowPool, VirtualRowPoolError,
    patch::{CompiledModule, MountedBlueprint},
    schema::{PartSpec, PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BaseRuntime, ControlEvent, ControlInput, ControlState, RoutedInput,
    collection::{ItemFocusRequest, selected_keys},
    presenting_root, rtl, within,
};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlProjector, ControlSpec, EditKey,
    PartCardinality as Count, PartId, PartOwner, PortKind, Typeahead,
    controls::{Behavior, drag_number::scalar},
    fuzzy::{FuzzyMatch, fuzzy_match},
    projector::{Projection, activation},
    registry::{CONTENT, INPUT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
    spec::ControlPortSpec,
    virtual_axis::{ScrollAlign, ScrollAnchor, SizeModel, VirtualAxis},
};

const ROW_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const INDENT: PartId = PartId("indent");
const TREE_PARTS: [ControlPartSpec; 5] = [
    ControlPartSpec::new(CONTENT.0, Count::One),
    ControlPartSpec::new(ITEM.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDENT.0, Count::ZeroOrMore),
    ControlPartSpec::new(INPUT.0, Count::ZeroOrMore),
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrMore),
];
const TREE_SCHEMA: [PartSpec; 5] = schema_parts(TREE_PARTS);
const ROW_FIELDS: [&str; 2] = ["row_key", "label"];
const AUTO_EXPAND: Duration = Duration::from_millis(500);
const NAV_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::F2)
    .union(Typeahead::KEYS);
const ROW_OUTPUTS: &[&str] = &[
    "data-state",
    "data-active",
    "data-disabled",
    "data-depth",
    "data-editing",
    "data-drop-zone",
];

pub(crate) const TREE_VIEW: ControlSpec = ControlSpec {
    tag: "tree_view",
    kind: ControlKind::TreeView,
    sandbox_tag: SandboxTags::BOX,
    parts: &TREE_PARTS,
    ports: &[
        value_ports(ROW_VALUE)[0],
        value_ports(ROW_VALUE)[1],
        action_port("rename"),
        action_port("select"),
        action_port("activate"),
        action_port("expand"),
        action_port("delete"),
        action_port("drop"),
    ],
    schema_parts: &TREE_SCHEMA,
    focus_owner: None,
    active_descendant_target: Some(ITEM),
    keyed_parts: &[ITEM],
    visual_outputs: ROW_OUTPUTS,
    parked_input_keepalive: false,
    properties: &[
        ROW_VALUE.value_properties()[0],
        ROW_VALUE.value_properties()[1],
        PropSpec::new("row-height", PropType::Scalar),
        PropSpec::new("row-template", PropType::Text),
        PropSpec::new("row-capacity", PropType::Value(ValueKind::I64)),
        PropSpec::new("row-overscan", PropType::Value(ValueKind::I64)),
        PropSpec::new("selection-mode", PropType::Enum(&["single", "multiple"])),
        PropSpec::new("indentation", PropType::Scalar),
        PropSpec::new("drag-kind", PropType::Value(ValueKind::I64)),
        PropSpec::new("activate-on-click", PropType::Value(ValueKind::Bool)),
    ],
    projections: &[
        project(None, Role::Tree, PseudoState::INVALID, &["data-invalid"]),
        project(
            Some(ITEM),
            Role::TreeItem,
            PseudoState::SELECTED
                .union(PseudoState::OPEN)
                .union(PseudoState::DISABLED),
            ROW_OUTPUTS,
        ),
        project(
            Some(TRIGGER),
            Role::Button,
            PseudoState::OPEN.union(PseudoState::DISABLED),
            &["data-state"],
        ),
        project(Some(INPUT), Role::TextInput, PseudoState::empty(), &[]),
    ],
};

/// A row in caller-supplied sibling order. Keys are unique across the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub key: RowKey,
    pub label: SmolStr,
    pub parent: Option<RowKey>,
    pub expanded: bool,
    pub disabled: bool,
}

impl TreeRow {
    pub fn new(key: impl Into<RowKey>, label: impl Into<SmolStr>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            parent: None,
            expanded: false,
            disabled: false,
        }
    }
}

/// The fixed-topology template must declare writable local `row_key` and `label`
/// strings and one `item` part. Optional `trigger` and plain-text `input` parts
/// are descendants of `item`. The parent document supplies a `content` host slot
/// in a vertical scroll viewport and may bind `on-rename` on `tree_view`.
#[derive(Debug, Clone)]
pub struct TreeViewSkin {
    module: Arc<CompiledModule>,
    template: SmolStr,
    capacity: usize,
    overscan: usize,
    drag_kind: Option<DragKindId>,
}

impl TreeViewSkin {
    /// Capacity covers the viewport and any offscreen editing or dragging row.
    /// Overscan uses the remaining slots.
    pub fn new(module: Arc<CompiledModule>, template: impl Into<SmolStr>, capacity: usize) -> Self {
        Self {
            module,
            template: template.into(),
            capacity,
            overscan: 1,
            drag_kind: None,
        }
    }

    #[must_use]
    pub fn with_overscan(mut self, overscan: usize) -> Self {
        self.overscan = overscan;
        self
    }

    #[must_use]
    pub fn with_drag_kind(mut self, kind: DragKindId) -> Self {
        self.drag_kind =
            (!matches!(kind, DragKindId::DOCK | DragKindId::EXTERNAL_FILES)).then_some(kind);
        self
    }

    fn authored(mount: &MountedBlueprint, store: &DataStore, root: NodeId) -> Option<Self> {
        let name = mount.active_prop(store, root, "row-template")?;
        let name = name.as_str()?;
        if name.trim().is_empty() {
            return None;
        }
        let template = mount.resolve_entry_template(root, name)?;
        let integer = |prop| {
            mount
                .active_prop(store, root, prop)
                .and_then(|value| value.as_i64())
        };
        let capacity =
            usize::try_from(integer("row-capacity").unwrap_or(32).max(1)).unwrap_or(usize::MAX);
        let overscan = usize::try_from(integer("row-overscan").unwrap_or(2).max(0))
            .unwrap_or(usize::MAX)
            .min(capacity - 1);
        Some(Self::new(Arc::clone(mount.module()), template, capacity).with_overscan(overscan))
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.template == other.template
            && self.capacity == other.capacity
            && self.overscan == other.overscan
            && self.drag_kind == other.drag_kind
    }
}

#[derive(Debug)]
pub enum TreeViewError {
    Unavailable,
    DuplicateKey(RowKey),
    MissingParent(RowKey),
    Cycle,
    RowPart {
        name: &'static str,
        requirement: &'static str,
    },
    InvalidGeometry,
    Pool(VirtualRowPoolError),
}

impl fmt::Display for TreeViewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => {
                formatter.write_str("tree view or its content host slot is unavailable")
            }
            Self::DuplicateKey(key) => write!(formatter, "duplicate tree row key `{key}`"),
            Self::MissingParent(key) => write!(formatter, "tree row parent `{key}` does not exist"),
            Self::Cycle => formatter.write_str("tree row parents form a cycle"),
            Self::RowPart { name, requirement } => {
                write!(formatter, "tree row part `{name}` {requirement}")
            }
            Self::InvalidGeometry => {
                formatter.write_str("tree view extent exceeds the layout range")
            }
            Self::Pool(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for TreeViewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pool(error) => Some(error),
            _ => None,
        }
    }
}

impl From<VirtualRowPoolError> for TreeViewError {
    fn from(error: VirtualRowPoolError) -> Self {
        Self::Pool(error)
    }
}

impl From<fret_core::TreeError> for TreeViewError {
    fn from(error: fret_core::TreeError) -> Self {
        Self::Pool(error.into())
    }
}

/// A vertical guide segment in a row. Coordinates are fractions of the row's height.
#[derive(Debug, Clone, PartialEq)]
pub struct IndentGuideSpan {
    pub ancestor: RowKey,
    pub depth: usize,
    pub span: Range<f32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndentGuides {
    pub spans: SmallVec<[IndentGuideSpan; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeRowInfo<'a> {
    pub row: &'a TreeRow,
    pub depth: usize,
    pub index: usize,
    pub position_in_set: usize,
    pub size_of_set: usize,
    pub expanded: bool,
    pub matched: Option<&'a FuzzyMatch>,
}

/// Viewport-relative metadata for a presentation-only sticky parent.
#[derive(Debug, Clone, PartialEq)]
pub struct StickyParent {
    pub key: RowKey,
    pub label: SmolStr,
    pub depth: usize,
    pub offset: f64,
}

#[derive(Debug, Clone, Copy)]
struct Visible {
    index: usize,
    position: usize,
    size: usize,
    end: usize,
}

#[derive(Debug)]
struct Entry {
    row: TreeRow,
    parent: Option<usize>,
    children: Vec<usize>,
    depth: usize,
    matched: Option<FuzzyMatch>,
    kept: bool,
    visible: Option<Visible>,
}

#[derive(Debug, Default)]
struct Model {
    entries: Vec<Entry>,
    indices: FxHashMap<RowKey, usize>,
    roots: Vec<usize>,
    preorder: Vec<usize>,
    visible: Vec<usize>,
    enabled: Vec<usize>,
    query: SmolStr,
}

impl Model {
    fn new(rows: impl IntoIterator<Item = TreeRow>) -> Result<Self, TreeViewError> {
        let mut model = Self::default();
        for row in rows {
            if model
                .indices
                .insert(row.key.clone(), model.entries.len())
                .is_some()
            {
                return Err(TreeViewError::DuplicateKey(row.key));
            }
            model.entries.push(Entry {
                row,
                parent: None,
                children: Vec::new(),
                depth: 0,
                matched: None,
                kept: true,
                visible: None,
            });
        }
        for index in 0..model.entries.len() {
            if let Some(key) = &model.entries[index].row.parent {
                let parent = model
                    .indices
                    .get(key)
                    .copied()
                    .ok_or_else(|| TreeViewError::MissingParent(key.clone()))?;
                model.entries[index].parent = Some(parent);
                model.entries[parent].children.push(index);
            } else {
                model.roots.push(index);
            }
        }
        let mut pending: Vec<_> = model.roots.iter().rev().copied().collect();
        while let Some(index) = pending.pop() {
            let entries = &mut model.entries;
            entries[index].depth = entries[index]
                .parent
                .map_or(0, |parent| entries[parent].depth + 1);
            pending.extend(entries[index].children.iter().rev().copied());
            model.preorder.push(index);
        }
        if model.preorder.len() != model.entries.len() {
            return Err(TreeViewError::Cycle);
        }
        model.rebuild();
        Ok(model)
    }

    fn get(&self, key: &str) -> Option<&Entry> {
        Some(&self.entries[*self.indices.get(key)?])
    }

    fn focus_index(&self, key: &str) -> Option<usize> {
        let entry = self.get(key).filter(|entry| !entry.row.disabled)?;
        Some(entry.visible?.index)
    }

    fn restore_index(&self, key: &str, previous: usize, parent: Option<&str>) -> Option<usize> {
        self.focus_index(key).or_else(|| {
            let siblings = if let Some(parent) = parent {
                &self.get(parent)?.children
            } else {
                &self.roots
            };
            siblings
                .iter()
                .filter_map(|&index| {
                    let entry = &self.entries[index];
                    (!entry.row.disabled).then_some(entry.visible?.index)
                })
                .min_by_key(|&index| (index < previous, index.abs_diff(previous)))
                .or_else(|| parent.and_then(|key| self.focus_index(key)))
        })
    }

    fn rebuild(&mut self) {
        let filtering = !self.query.is_empty();
        self.visible.clear();
        self.enabled.clear();
        for entry in &mut self.entries {
            entry.visible = None;
            entry.matched = filtering
                .then(|| fuzzy_match(&entry.row.label, &self.query))
                .flatten();
            entry.kept = !filtering || entry.matched.is_some();
        }
        if filtering {
            for &index in self.preorder.iter().rev() {
                if self.entries[index].kept
                    && let Some(parent) = self.entries[index].parent
                {
                    self.entries[parent].kept = true;
                }
            }
        }
        let mut pending = Vec::new();
        push_siblings(&mut pending, &self.entries, &self.roots);
        while let Some((index, position, size)) = pending.pop() {
            let visible = self.visible.len();
            self.visible.push(index);
            self.entries[index].visible = Some(Visible {
                index: visible,
                position,
                size,
                end: visible + 1,
            });
            let entry = &self.entries[index];
            if !entry.row.disabled {
                self.enabled.push(visible);
            }
            if filtering || entry.row.expanded {
                push_siblings(&mut pending, &self.entries, &entry.children);
            }
        }
        for &index in self.visible.iter().rev() {
            if let Some(parent) = self.entries[index].parent
                && let Some(end) = self.entries[index].visible.map(|visible| visible.end)
                && let Some(visible) = self.entries[parent].visible.as_mut()
            {
                visible.end = visible.end.max(end);
            }
        }
    }

    fn key(&self, index: usize) -> Option<&RowKey> {
        self.visible
            .get(index)
            .map(|&entry| &self.entries[entry].row.key)
    }

    fn visible_ancestor(&self, key: &str) -> Option<&Entry> {
        successors(self.get(key), |entry| {
            entry.parent.map(|index| &self.entries[index])
        })
        .find(|entry| entry.visible.is_some() && !entry.row.disabled)
    }

    fn can_drop(&self, from: &str, to: &str, zone: DropZone) -> bool {
        let Some((&from, &to)) = self.indices.get(from).zip(self.indices.get(to)) else {
            return false;
        };
        if from == to || self.entries[from].row.disabled || self.entries[to].row.disabled {
            return false;
        }
        let parent = match zone {
            DropZone::Inside => Some(to),
            DropZone::Before | DropZone::After => self.entries[to].parent,
        };
        !successors(parent, |&index| self.entries[index].parent).any(|index| index == from)
    }
}

fn push_siblings(pending: &mut Vec<(usize, usize, usize)>, entries: &[Entry], siblings: &[usize]) {
    let size = siblings
        .iter()
        .filter(|&&index| entries[index].kept)
        .count();
    pending.extend(
        siblings
            .iter()
            .rev()
            .copied()
            .filter(|&index| entries[index].kept)
            .enumerate()
            .map(|(index, entry)| (entry, size - index, size)),
    );
}

#[derive(Debug, Clone, Copy)]
struct RowParts {
    item: NodeId,
    indent: Option<NodeId>,
    trigger: Option<NodeId>,
    input: Option<NodeId>,
}

impl RowParts {
    fn read(tree: &UiTree, mount: &MountedBlueprint) -> Result<Self, TreeViewError> {
        let part = |role: PartId| {
            let mut nodes = mount
                .live_nodes()
                .filter(|&node| mount.part(node) == Some(role.0));
            let node = nodes.next();
            if nodes.next().is_some() {
                return Err(TreeViewError::RowPart {
                    name: role.0,
                    requirement: "must be unique",
                });
            }
            Ok(node)
        };
        let item = part(ITEM)?.ok_or(TreeViewError::RowPart {
            name: ITEM.0,
            requirement: "is required",
        })?;
        let indent = part(INDENT)?;
        let trigger = part(TRIGGER)?;
        let input = part(INPUT)?;
        for (role, node) in [(INDENT, indent), (TRIGGER, trigger), (INPUT, input)] {
            if node.is_some_and(|node| !within(tree, node, item)) {
                return Err(TreeViewError::RowPart {
                    name: role.0,
                    requirement: "must be inside `item`",
                });
            }
        }
        if input.is_some_and(|node| {
            !matches!(tree.kind(node), Some(NodeKind::Text(_)))
                || mount.write_binding(node, "value").is_some()
                || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        }) {
            return Err(TreeViewError::RowPart {
                name: INPUT.0,
                requirement: "must be unbound, unmasked text",
            });
        }
        Ok(Self {
            item,
            indent,
            trigger,
            input,
        })
    }

    fn nodes(self) -> impl Iterator<Item = (PartId, NodeId)> {
        [
            (ITEM, Some(self.item)),
            (INDENT, self.indent),
            (TRIGGER, self.trigger),
            (INPUT, self.input),
        ]
        .into_iter()
        .filter_map(|(part, node)| Some((part, node?)))
    }
}

#[derive(Debug)]
struct Rows {
    pool: VirtualRowPool<RowKey>,
    skin: TreeViewSkin,
    host: RowHost,
    canvas: NodeId,
    drag_kind: Option<DragKindId>,
    slots: FxHashMap<NodeId, RowParts>,
    live: FxHashMap<RowKey, RowParts>,
    by_node: FxHashMap<NodeId, RowKey>,
    draggable: FxHashMap<NodeId, SlotToken>,
    drag: Option<RowDrag>,
    window: Vec<usize>,
    last_viewport: Option<(f64, f64, f64)>,
    dirty: bool,
    pending_scroll: Option<f64>,
    sticky: Option<StickyParent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowHost {
    content: NodeId,
    viewport: NodeId,
    surface: NodeId,
}

#[derive(Debug)]
struct PendingSkin {
    host: RowHost,
    skin: TreeViewSkin,
    last_viewport: (f64, f64, f64),
    last_row_height: f32,
}

impl PendingSkin {
    fn should_retry(&self, tree: &UiTree, row_height: f32) -> bool {
        self.last_row_height != row_height
            || self.last_viewport != self.host.measure(tree, None, row_height)
    }
}

#[derive(Debug)]
struct Rename {
    key: RowKey,
    editor: NodeId,
    token: SlotToken,
    seat: SeatId,
    surface: NodeId,
    presenting: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DropHover {
    source: SlotToken,
    target: SlotToken,
    node: NodeId,
    zone: DropZone,
}

#[derive(Debug)]
struct RowDrag {
    pointer: PointerId,
    source: NodeId,
    token: SlotToken,
    keys: SmallVec<[RowKey; 2]>,
    payload: DragPayload,
}

impl RowDrag {
    fn allows(&self, model: &Model, target: &str, zone: DropZone) -> bool {
        self.keys
            .iter()
            .all(|from| model.can_drop(from, target, zone))
    }
}

/// Retained tree state and a bounded projection of its logical rows.
#[derive(Debug)]
pub struct TreeView {
    model: Model,
    rows: Option<Rows>,
    skin_override: Option<TreeViewSkin>,
    pending_skin: Option<PendingSkin>,
    row_height: f32,
    indentation: f32,
    drag_kind: Option<DragKindId>,
    active: FxHashMap<SeatId, RowKey>,
    focus_requests: SmallVec<[ItemFocusRequest; 1]>,
    selection_anchor: FxHashMap<SeatId, RowKey>,
    multiple: bool,
    activate_on_click: bool,
    typeahead: Typeahead,
    rename: Option<Rename>,
    hover: Option<DropHover>,
    dwell: Duration,
}

impl TreeView {
    pub(crate) fn typeahead_active(&self, now: std::time::Duration) -> bool {
        self.typeahead.is_active(now)
    }
    pub(crate) fn new(_: ControlKind) -> Self {
        Self {
            model: Model::default(),
            rows: None,
            skin_override: None,
            pending_skin: None,
            row_height: 24.0,
            indentation: 0.0,
            drag_kind: None,
            active: FxHashMap::default(),
            focus_requests: SmallVec::new(),
            selection_anchor: FxHashMap::default(),
            multiple: false,
            activate_on_click: false,
            typeahead: Typeahead::default(),
            rename: None,
            hover: None,
            dwell: Duration::ZERO,
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.multiple = prop("selection-mode").as_str() == Some("multiple");
        self.activate_on_click = prop("activate-on-click") == UiValue::Bool(true);
        let height = scalar(&prop("row-height"))
            .map(|value| value as f32)
            .filter(|height| height.is_finite() && *height > 0.0)
            .unwrap_or(24.0);
        let indentation = scalar(&prop("indentation"))
            .map(|value| value as f32)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or_default();
        let drag_kind = prop("drag-kind")
            .as_i64()
            .and_then(|value| u32::try_from(value).ok())
            .map(DragKindId)
            .filter(|kind| !matches!(*kind, DragKindId::DOCK | DragKindId::EXTERNAL_FILES));
        if self.row_height != height
            || self.indentation != indentation
            || self.drag_kind != drag_kind
        {
            self.row_height = height;
            self.indentation = indentation;
            self.drag_kind = drag_kind;
            self.invalidate_rows();
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        if self.multiple {
            UiValue::List(Default::default())
        } else {
            UiValue::Null
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        match value {
            UiValue::Null => true,
            UiValue::Str(key) => !self.multiple && self.model.indices.contains_key(key.as_ref()),
            UiValue::List(keys) if self.multiple => keys.iter().all(|key| {
                key.as_str()
                    .is_some_and(|key| self.model.indices.contains_key(key))
            }),
            _ => false,
        }
    }

    fn select_value(
        &mut self,
        accepted: &UiValue,
        key: RowKey,
        seat: SeatId,
        extend: bool,
        toggle: bool,
    ) -> UiValue {
        if !self.multiple {
            return UiValue::from(key.as_str());
        }
        let mut selection = SelectionModel::new(SelectionMode::Multiple);
        let visible_index = |key: &str| self.model.get(key)?.visible.map(|row| row.index);
        if let Some((anchor, index, end)) = self
            .selection_anchor
            .get(&seat)
            .filter(|_| extend)
            .and_then(|anchor| Some((anchor, visible_index(anchor)?, visible_index(&key)?)))
        {
            selection.select(anchor.clone(), &[], SelectionOp::Replace);
            let range = self.model.visible[index.min(end)..=index.max(end)]
                .iter()
                .map(|&index| &self.model.entries[index].row)
                .filter(|row| !row.disabled)
                .map(|row| row.key.clone());
            selection.extend_to(key, range);
        } else {
            self.selection_anchor.insert(seat, key.clone());
            if toggle {
                for old in selected_keys(accepted) {
                    if !selection.contains(old) && self.model.indices.contains_key(old) {
                        selection.select(old.into(), &[], SelectionOp::Toggle);
                    }
                }
            }
            selection.select(
                key,
                &[],
                if toggle {
                    SelectionOp::Toggle
                } else {
                    SelectionOp::Replace
                },
            );
        }
        let mut keys: Vec<_> = selection.iter().collect();
        keys.sort_unstable_by_key(|key| self.model.indices[*key]);
        UiValue::List(
            keys.into_iter()
                .map(|key| UiValue::from(key.as_str()))
                .collect(),
        )
    }

    pub fn visible_keys(&self) -> impl ExactSizeIterator<Item = &RowKey> + '_ {
        self.model
            .visible
            .iter()
            .map(|&index| &self.model.entries[index].row.key)
    }

    /// Reads the logical row, including rows hidden by a collapsed branch or a filter.
    pub fn row(&self, key: &str) -> Option<&TreeRow> {
        Some(&self.model.get(key)?.row)
    }

    pub fn row_info(&self, key: &str) -> Option<TreeRowInfo<'_>> {
        let entry = self.model.get(key)?;
        let visible = entry.visible?;
        Some(TreeRowInfo {
            row: &entry.row,
            depth: entry.depth,
            index: visible.index,
            position_in_set: visible.position,
            size_of_set: visible.size,
            expanded: visible.end > visible.index + 1,
            matched: entry.matched.as_ref(),
        })
    }

    pub fn indent_guides(&self, key: &str) -> Option<IndentGuides> {
        let mut entry = self.model.get(key)?;
        entry.visible?;
        let mut guides = IndentGuides::default();
        let mut nearest = true;
        while let Some(parent) = entry.parent.map(|index| &self.model.entries[index]) {
            let visible = entry.visible?;
            let continues = visible.position < visible.size;
            if continues || nearest {
                guides.spans.push(IndentGuideSpan {
                    ancestor: parent.row.key.clone(),
                    depth: parent.depth,
                    span: 0.0..if continues { 1.0 } else { 0.5 },
                });
            }
            nearest = false;
            entry = parent;
        }
        guides.spans.reverse();
        Some(guides)
    }

    pub fn sticky_parent(&self) -> Option<&StickyParent> {
        self.rows.as_ref()?.sticky.as_ref()
    }

    pub fn row_mount(&self, key: &RowKey) -> Option<&MountedBlueprint> {
        self.rows.as_ref()?.pool.row_mount(key)
    }

    /// Iterates resident template mounts, including parked slots with no key.
    pub fn row_slots(&self) -> impl Iterator<Item = (Option<&RowKey>, &MountedBlueprint)> + '_ {
        self.rows.iter().flat_map(|rows| rows.pool.slots())
    }

    /// Returns the logical key of a reveal request waiting for its row to bind.
    pub fn pending_focus_key(&self, seat: SeatId) -> Option<&RowKey> {
        self.focus_request(seat).map(|request| &request.key)
    }

    fn focus_request(&self, seat: SeatId) -> Option<&ItemFocusRequest> {
        self.focus_requests
            .iter()
            .find(|request| request.seat == seat)
    }

    fn cancel_focus_request(&mut self, seat: SeatId) {
        self.focus_requests.retain(|request| request.seat != seat);
    }

    pub fn row_node(&self, key: &str) -> Option<NodeId> {
        Some(self.rows.as_ref()?.live.get(key)?.item)
    }

    /// Returns each mounted row's key and semantic `item` node, in unspecified order.
    pub fn mounted_rows(&self) -> impl Iterator<Item = (&RowKey, NodeId)> + '_ {
        self.rows
            .iter()
            .flat_map(|rows| rows.live.iter().map(|(key, parts)| (key, parts.item)))
    }

    pub fn row_key(&self, part: NodeId) -> Option<&RowKey> {
        self.rows.as_ref()?.by_node.get(&part)
    }

    pub fn slot_token(&self, key: &RowKey) -> Option<SlotToken> {
        self.rows.as_ref()?.pool.slot_token(key)
    }

    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        self.rows
            .as_ref()
            .is_some_and(|rows| rows.pool.accepts_slot_token(token))
    }

    pub fn row_path(&self, key: &RowKey, field: &str) -> Option<PathId> {
        self.rows.as_ref()?.pool.row_path(key, field)
    }

    /// Captures current pooled endpoint identities before deferring a row action.
    pub fn guard_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedRowAction> {
        self.rows.as_ref()?.pool.guard_action(tree, store, action)
    }

    pub fn validate_action(&self, tree: &UiTree, action: GuardedRowAction) -> Option<UiAction> {
        self.rows.as_ref()?.pool.validate_action(tree, action)
    }

    pub fn resident_slots(&self) -> usize {
        self.rows
            .as_ref()
            .map_or(0, |rows| rows.pool.resident_slots())
    }

    fn axis(&self) -> Result<VirtualAxis, TreeViewError> {
        VirtualAxis::new(
            self.model.visible.len(),
            1,
            SizeModel::Uniform(f64::from(self.row_height)),
        )
        .filter(|axis| axis.total_size() <= f64::from(f32::MAX))
        .ok_or(TreeViewError::InvalidGeometry)
    }

    fn invalidate_rows(&mut self) {
        if let Some(rows) = &mut self.rows {
            rows.dirty = true;
        }
    }

    fn set_expanded(&mut self, key: &str, expanded: bool) -> bool {
        if !self.model.query.is_empty() {
            return false;
        }
        let Some(&index) = self.model.indices.get(key) else {
            return false;
        };
        let entry = &mut self.model.entries[index];
        if entry.row.disabled || entry.children.is_empty() || entry.row.expanded == expanded {
            return false;
        }
        entry.row.expanded = expanded;
        self.model.rebuild();
        self.invalidate_rows();
        true
    }

    fn active_entry(&self, value: &UiValue, seat: SeatId) -> Option<&Entry> {
        self.active
            .get(&seat)
            .and_then(|key| self.model.visible_ancestor(key))
            .or_else(|| self.default_active_entry(value))
    }

    fn navigation_entry(
        &self,
        tree: &UiTree,
        control_root: NodeId,
        accepted: &UiValue,
        seat: SeatId,
    ) -> Option<&Entry> {
        self.focus_request(seat)
            .filter(|request| request.is_current(tree, control_root))
            .and_then(|request| self.model.get(&request.key))
            .or_else(|| self.active_entry(accepted, seat))
    }

    fn default_active_entry(&self, value: &UiValue) -> Option<&Entry> {
        selected_keys(value)
            .find_map(|key| self.model.visible_ancestor(key))
            .or_else(|| {
                self.model
                    .enabled
                    .first()
                    .map(|&index| &self.model.entries[self.model.visible[index]])
            })
    }

    fn rename_binding_is_live(&self, tree: &UiTree, rename: &Rename) -> bool {
        self.slot_token(&rename.key) == Some(rename.token)
            && self
                .rows
                .as_ref()
                .and_then(|rows| rows.bound_parts(tree, &rename.key))
                .and_then(|parts| parts.input)
                == Some(rename.editor)
            && self
                .row_mount(&rename.key)
                .is_some_and(|mount| within(tree, rename.editor, mount.root()))
    }

    fn rename_is_current(&self, tree: &UiTree, root: NodeId, rename: &Rename) -> bool {
        self.model.focus_index(&rename.key).is_some()
            && rename.presenting == presenting_root(tree, root)
            && tree.focused_for_seat(rename.seat) == Some(rename.editor)
            && tree.can_interact_for_seat(
                rename.surface,
                rename.seat,
                rename.editor,
                Interaction::Edit,
            )
            && self.rename_binding_is_live(tree, rename)
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let active = self
            .active_entry(&control.accepted, SeatId::PRIMARY)
            .map(|entry| &entry.row.key);
        let editing = self.rename.as_ref().map(|rename| &rename.key);
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        root.semantics.multiselectable = self.multiple;
        root.semantics.active_descendant = active.and_then(|key| self.row_node(key));
        projector.project(tree, control.spec, control.root, None, root);
        let Some(rows) = &self.rows else {
            return;
        };
        let cursor = |entry: &Entry| {
            Some(LogicalFocusRow {
                key: entry.row.key.clone(),
                index: entry.visible?.index,
                parent: entry.row.parent.clone(),
            })
        };
        tree.set_logical_focus_cursors(
            control.root,
            self.default_active_entry(&control.accepted)
                .and_then(cursor),
            self.active.iter().filter_map(|(&seat, key)| {
                Some((seat, cursor(self.model.visible_ancestor(key)?)?))
            }),
        );
        for (key, parts) in &rows.live {
            let Some(info) = self.row_info(key) else {
                continue;
            };
            let entry = &self.model.entries[self.model.visible[info.index]];
            let branch = !entry.children.is_empty();
            let expandable = branch && self.model.query.is_empty() && !info.row.disabled;
            let mut pseudo = PseudoState::empty();
            pseudo.set(
                PseudoState::SELECTED,
                selected_keys(&control.accepted).any(|selected| selected == key.as_str()),
            );
            pseudo.set(PseudoState::OPEN, info.expanded);
            pseudo.set(PseudoState::DISABLED, info.row.disabled);
            let state = if info.expanded {
                "expanded"
            } else if branch {
                "collapsed"
            } else {
                "leaf"
            };
            let mut row = Projection {
                pseudo,
                state: Some(state),
                active: active == Some(key),
                ..Default::default()
            };
            row.attr("data-depth", info.depth.to_string());
            if editing == Some(key) {
                row.attr("data-editing", "true");
            }
            if let Some(hover) = self.hover.filter(|hover| hover.node == parts.item) {
                row.attr(
                    "data-drop-zone",
                    match hover.zone {
                        DropZone::Inside => "inside",
                        DropZone::Before => "before",
                        DropZone::After => "after",
                    },
                );
            }
            row.semantics.level = Some(info.depth);
            row.semantics.position_in_set = Some(info.position_in_set);
            row.semantics.size_of_set = Some(info.size_of_set);
            row.semantics.label = Some(info.row.label.clone());
            row.semantics.actions.set(
                SemanticsActions::ACTIVATE,
                control.writable() && !info.row.disabled,
            );
            row.semantics
                .actions
                .set(SemanticsActions::EXPAND, expandable && !info.expanded);
            row.semantics
                .actions
                .set(SemanticsActions::COLLAPSE, expandable && info.expanded);
            projector.project(tree, control.spec, parts.item, Some(ITEM), row);
            if let Some(trigger) = parts.trigger {
                let mut disclosure = Projection {
                    pseudo,
                    state: Some(state),
                    ..Default::default()
                };
                disclosure
                    .semantics
                    .actions
                    .set(SemanticsActions::ACTIVATE, expandable);
                projector.project(tree, control.spec, trigger, Some(TRIGGER), disclosure);
                tree.set_control_hidden(trigger, !branch);
            }
            if let Some(editor) = parts.input {
                projector.project(
                    tree,
                    control.spec,
                    editor,
                    Some(INPUT),
                    Projection::default(),
                );
                tree.set_control_hidden(editor, editing != Some(key));
            }
        }
    }
}

impl Rows {
    fn mount(tree: &mut UiTree, host: RowHost, skin: TreeViewSkin) -> Result<Self, TreeViewError> {
        if skin.capacity == 0 {
            return Err(VirtualRowPoolError::Capacity(0).into());
        }
        let canvas = tree.spawn_child(
            host.content,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.overflow_anchor = OverflowAnchor::None;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )?;
        Ok(Self {
            pool: VirtualRowPool::new(
                Arc::clone(&skin.module),
                skin.template.clone(),
                skin.capacity,
                ROW_FIELDS,
            )
            .with_presenting_surface(host.surface),
            host,
            canvas,
            drag_kind: skin.drag_kind,
            skin,
            slots: FxHashMap::default(),
            live: FxHashMap::default(),
            by_node: FxHashMap::default(),
            draggable: FxHashMap::default(),
            drag: None,
            window: Vec::new(),
            last_viewport: None,
            dirty: true,
            pending_scroll: None,
            sticky: None,
        })
    }

    fn viewport(&self, tree: &UiTree, row_height: f32) -> (f64, f64, f64) {
        self.host.measure(tree, Some(self.canvas), row_height)
    }

    fn reveal_offset(
        &self,
        tree: &UiTree,
        axis: &VirtualAxis,
        row_height: f32,
        index: usize,
    ) -> Option<(f64, f64)> {
        let (native, extent, origin) = self.viewport(tree, row_height);
        let offset = axis.scroll_to_index(
            index,
            ScrollAlign::Nearest,
            self.pending_scroll.unwrap_or(native),
            extent,
        )?;
        Some((offset, origin))
    }

    fn scroll_to(&self, tree: &mut UiTree, offset: f64, origin: f64) -> bool {
        let viewport = self.host.viewport;
        let mut requested = tree.scroll_offset(viewport);
        requested[1] = (offset + origin).max(0.0) as f32;
        if tree.scroll_offset(viewport) != requested {
            let _ = tree.set_scroll_offset(viewport, requested);
        }
        tree.scroll_offset(viewport) == requested
    }

    fn bound_parts(&self, tree: &UiTree, key: &RowKey) -> Option<RowParts> {
        let root = self.pool.row_mount(key)?.root();
        let parts = *self.live.get(key)?;
        (tree.parent(root) == Some(self.canvas)
            && tree.kind(parts.item).is_some()
            && within(tree, parts.item, root))
        .then_some(parts)
    }

    fn probe_empty(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), TreeViewError> {
        let key = RowKey::default();
        let values = [UiValue::from(key.as_str()), UiValue::from("")];
        self.pool
            .reconcile(tree, store, self.canvas, [(key.clone(), values.as_slice())])?;
        let mount = self
            .pool
            .row_mount(&key)
            .ok_or(VirtualRowPoolError::Detached)?;
        self.slots
            .insert(mount.root(), RowParts::read(tree, mount)?);
        self.pool.reconcile(tree, store, self.canvas, [])?;
        Ok(())
    }

    fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        model: &Model,
        axis: &VirtualAxis,
        geometry: [f32; 2],
        rename: Option<&Rename>,
    ) -> Result<(), TreeViewError> {
        let [row_height, indentation] = geometry;
        let viewport = self.viewport(tree, row_height);
        let (native, extent, origin) = viewport;
        let requested = self.pending_scroll.unwrap_or(native);
        let frame = axis.begin_frame(requested, extent, ScrollAnchor::Start);
        let mut pins = SmallVec::<[usize; 2]>::new();
        pins.extend(rename.and_then(|rename| model.focus_index(&rename.key)));
        pins.extend(
            self.live
                .iter()
                .filter(|(_, parts)| tree.drag_source_active(parts.item))
                .filter_map(|(key, _)| model.focus_index(key)),
        );
        let plan = axis.plan(&frame, self.skin.overscan, &[], &[]);
        pins.retain(|index| !plan.visible.contains(index));
        pins.sort_unstable();
        pins.dedup();
        let capacity = self.skin.capacity;
        if plan.visible.len() + pins.len() > capacity {
            return Err(VirtualRowPoolError::Capacity(capacity).into());
        }
        let mut start = plan.visible.start;
        let mut end = plan.visible.end;
        let mut remaining = capacity - plan.visible.len() - pins.len();
        while remaining > 0 && (start > plan.window.start || end < plan.window.end) {
            if start > plan.window.start {
                start -= 1;
                remaining -= usize::from(!pins.contains(&start));
            }
            if remaining > 0 && end < plan.window.end {
                remaining -= usize::from(!pins.contains(&end));
                end += 1;
            }
        }
        let mut window: Vec<_> = (start..end)
            .chain(
                pins.into_iter()
                    .filter(|index| !(start..end).contains(index)),
            )
            .collect();
        window.sort_unstable();
        if self.dirty || self.window != window {
            let extent = Length::Px(axis.total_size() as f32);
            tree.node_mut(self.canvas)?
                .edit_style(|style| style.height = extent)?;
            let values: Vec<_> = window
                .iter()
                .map(|&index| {
                    let row = &model.entries[model.visible[index]].row;
                    (
                        row.key.clone(),
                        [
                            UiValue::from(row.key.as_str()),
                            UiValue::from(row.label.as_str()),
                        ],
                    )
                })
                .collect();
            self.pool.reconcile(
                tree,
                store,
                self.canvas,
                values
                    .iter()
                    .map(|(key, values)| (key.clone(), values.as_slice())),
            )?;
            self.live.clear();
            self.by_node.clear();
            for (&index, (key, values)) in window.iter().zip(values) {
                let mount = self
                    .pool
                    .row_mount(&key)
                    .ok_or(VirtualRowPoolError::Detached)?;
                let root = mount.root();
                let parts = match self.slots.entry(root) {
                    std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        *entry.insert(RowParts::read(tree, mount)?)
                    }
                };
                let [_, label] = values;
                if let Some(path) = self.pool.row_path(&key, "label")
                    && let Some(token) = self.pool.slot_token(&key)
                    && store.get(path) != Some(&label)
                {
                    let _ = self.pool.set_guarded(store, token, path, label);
                }
                let depth = model.entries[model.visible[index]].depth;
                let indent_px = depth as f32 * indentation;
                if let Some(indent) = parts.indent {
                    tree.node_mut(indent)?.edit_style(|style| {
                        style.width = Length::Px(indent_px);
                        style.flex_shrink = 0.0;
                    })?;
                }
                tree.node_mut(root)?.edit_style(|style| {
                    style.position = Position::Absolute;
                    style.inset.top = Length::Px(axis.prefix(index) as f32);
                    style.inset.start = Length::Px(if parts.indent.is_some() {
                        0.0
                    } else {
                        indent_px
                    });
                    style.inset.end = Length::Px(0.0);
                    style.width = Length::Auto;
                    style.height = Length::Px(row_height);
                    style.overflow_anchor = OverflowAnchor::None;
                    style.pointer_filter = PointerFilter::IgnoreSelf;
                })?;
                self.by_node
                    .extend(parts.nodes().map(|(_, node)| (node, key.clone())));
                self.live.insert(key, parts);
            }
            self.register_drag_rows(tree, model);
            self.window = window;
            self.dirty = false;
        }
        if self.pending_scroll.is_some() || native > axis.scroll_limit(extent) {
            self.pending_scroll =
                (!self.scroll_to(tree, plan.scroll_offset, origin)).then_some(plan.scroll_offset);
        }
        self.sticky = model
            .visible
            .get(plan.visible.start)
            .and_then(|&index| {
                let parent = &model.entries[model.entries[index].parent?];
                let visible = parent.visible?;
                let start = axis.prefix(visible.index);
                (start < plan.scroll_offset).then(|| StickyParent {
                    key: parent.row.key.clone(),
                    label: parent.row.label.clone(),
                    depth: parent.depth,
                    offset: (axis.prefix(visible.end) - plan.scroll_offset - f64::from(row_height))
                        .min(0.0),
                })
            })
            .filter(|_| !plan.visible.is_empty());
        self.last_viewport = Some(viewport);
        Ok(())
    }

    fn register_drag_rows(&mut self, tree: &mut UiTree, model: &Model) {
        let Some(kind) = self.drag_kind else {
            return;
        };
        let previous = std::mem::take(&mut self.draggable);
        for (key, parts) in &self.live {
            if model.get(key).is_some_and(|entry| !entry.row.disabled)
                && let Some(token) = self.pool.slot_token(key)
            {
                if previous.get(&parts.item) != Some(&token) {
                    let mut payload = DragPayload::new(kind, tree.semantics_id(parts.item));
                    payload.text = Some(key.clone());
                    tree.set_drag_source(parts.item, Some(payload));
                    let _ =
                        tree.set_drag_preview(parts.item, Some(DragPreview::subtree(parts.item)));
                }
                self.draggable.insert(parts.item, token);
            }
        }
        for node in previous
            .into_keys()
            .filter(|node| !self.draggable.contains_key(node))
        {
            tree.set_drag_source(node, None);
            tree.set_drop_target(node, None);
        }
        self.register_drop_targets(tree, model);
    }

    fn register_drop_targets(&self, tree: &mut UiTree, model: &Model) {
        let Some(kind) = self.drag_kind else {
            return;
        };
        let from = self
            .drag
            .as_ref()
            .filter(|drag| self.pool.accepts_slot_token(drag.token));
        let mut target = DropTarget::new(kind);
        target.zones = DropZones::VerticalInset;
        for (key, parts) in &self.live {
            let allowed = from.is_some_and(|drag| drag.allows(model, key, DropZone::Inside));
            tree.set_drop_target(parts.item, allowed.then(|| target.clone()));
        }
    }

    fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) {
        let _ = self.pool.unmount(tree, store);
        let _ = tree.remove_subtree(self.canvas);
    }
}

impl RowHost {
    fn measure(self, tree: &UiTree, canvas: Option<NodeId>, row_height: f32) -> (f64, f64, f64) {
        let measured = tree.scroll_viewport_rect(self.viewport);
        let extent = measured
            .map(|rect| rect.height)
            .filter(|&height| height > 0.0)
            .or_else(|| match tree.style(self.viewport)?.height {
                Length::Px(height) if height > 0.0 => Some(height),
                _ => None,
            })
            .unwrap_or(row_height);
        let origin = canvas
            .and_then(|canvas| tree.bounds(canvas))
            .or_else(|| tree.bounds(self.content))
            .zip(tree.bounds(self.viewport))
            .map_or(0.0, |(content, viewport)| {
                f64::from(content.y - viewport.y - measured.map_or(0.0, |rect| rect.y))
            });
        (
            f64::from(tree.scroll_offset(self.viewport)[1]) - origin,
            f64::from(extent),
            origin,
        )
    }
}

impl BaseRuntime {
    pub fn tree_view(&self, id: ControlId) -> Option<&TreeView> {
        match &self.controls.get(id)?.behavior {
            Behavior::TreeView(view) => Some(view),
            _ => None,
        }
    }

    fn tree_view_mut(&mut self, id: ControlId) -> Option<&mut TreeView> {
        match &mut self.controls.get_mut(id)?.behavior {
            Behavior::TreeView(view) => Some(view),
            _ => None,
        }
    }

    /// Installs a Rust skin override at this tree view's `content` part.
    pub fn set_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
        skin: TreeViewSkin,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) || mount.tree_id() != tree.id() {
            return Err(TreeViewError::Unavailable);
        }
        let host = self.tree_view_host(tree, mount, id)?;
        self.install_tree_view_skin(tree, store, id, host, skin.clone())?;
        self.refresh_tree_view(tree, store, id)?;
        self.tree_view_mut(id)
            .ok_or(TreeViewError::Unavailable)?
            .skin_override = Some(skin);
        Ok(())
    }

    fn tree_view_host(
        &self,
        tree: &UiTree,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> Result<RowHost, TreeViewError> {
        let control = self.state(id).ok_or(TreeViewError::Unavailable)?;
        let content = control
            .part(CONTENT)
            .filter(|&node| mount.is_host_container(node))
            .ok_or(TreeViewError::RowPart {
                name: CONTENT.0,
                requirement: "must be a host slot",
            })?;
        let viewport = successors(Some(content), |&node| tree.parent(node))
            .take_while(|&node| within(tree, node, control.root))
            .find(|&node| {
                tree.style(node)
                    .is_some_and(|style| style.overflow_y == Overflow::Scroll)
            })
            .ok_or(TreeViewError::RowPart {
                name: CONTENT.0,
                requirement: "must be in a vertical scroll viewport",
            })?;
        Ok(RowHost {
            content,
            viewport,
            surface: mount.presenting_surface(),
        })
    }

    fn install_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) -> Result<(), TreeViewError> {
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let axis = view.axis()?;
        let mut rows = Rows::mount(tree, host, skin)?;
        rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
        let initialized = if view.model.visible.is_empty() {
            rows.probe_empty(tree, store)
        } else {
            rows.sync(
                tree,
                store,
                &view.model,
                &axis,
                [view.row_height, view.indentation],
                None,
            )
        };
        if let Err(error) = initialized {
            rows.unmount(tree, store);
            return Err(error);
        }
        self.retire_tree_view(tree, store, id);
        self.tree_view_mut(id)
            .ok_or(TreeViewError::Unavailable)?
            .rows = Some(rows);
        self.pooled_trees.insert(id);
        Ok(())
    }

    fn try_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) {
        if self
            .install_tree_view_skin(tree, store, id, host, skin.clone())
            .is_ok()
        {
            return;
        }
        if self
            .tree_view(id)
            .and_then(|view| view.rows.as_ref())
            .is_some_and(|rows| rows.host != host || tree.parent(rows.canvas) != Some(host.content))
        {
            self.retire_tree_view(tree, store, id);
        }
        if let Some(view) = self.tree_view_mut(id) {
            // Keep the last usable rows while the candidate waits for new geometry or capacity.
            view.pending_skin = Some(PendingSkin {
                host,
                skin,
                last_viewport: host.measure(tree, None, view.row_height),
                last_row_height: view.row_height,
            });
            self.pooled_trees.insert(id);
        }
    }

    /// Replaces the logical rows. Surviving visible keys keep their pooled slots.
    pub fn set_tree_view_rows(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        rows: impl IntoIterator<Item = TreeRow>,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let mut model = Model::new(rows)?;
        if !view.model.query.is_empty() {
            model.query = view.model.query.clone();
            model.rebuild();
        }
        view.active.retain(|_, key| model.indices.contains_key(key));
        view.model = model;
        view.invalidate_rows();
        self.refresh_tree_view(tree, store, id)
    }

    /// Filters labels while retaining ancestors, without editing the expansion state.
    pub fn set_tree_view_filter(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        query: &str,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let query = query.trim();
        if view.model.query != query {
            view.model.query = query.into();
            view.model.rebuild();
            view.invalidate_rows();
            if let Some(rows) = &mut view.rows {
                rows.pending_scroll = Some(0.0);
            }
        }
        self.refresh_tree_view(tree, store, id)
    }

    pub fn set_tree_row_expanded(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        key: &str,
        expanded: bool,
    ) -> Result<bool, TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let changed = self
            .tree_view_mut(id)
            .ok_or(TreeViewError::Unavailable)?
            .set_expanded(key, expanded);
        if changed {
            self.refresh_tree_view(tree, store, id)?;
        }
        Ok(changed)
    }

    /// Focuses the tree container and requests a reveal of an eligible logical row.
    /// The row becomes the active descendant when [`Self::refresh_tree_view`] binds it.
    pub fn focus_tree_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(control) = self.controls.get_mut(id) else {
            return false;
        };
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let (Some(index), Ok(axis), Some(rows)) =
            (view.model.focus_index(key), view.axis(), &view.rows)
        else {
            return false;
        };
        if view.rename.is_some() {
            return false;
        }
        let Some(request) = ItemFocusRequest::begin(tree, surface, control.root, seat, key.into())
        else {
            return false;
        };
        if view
            .focus_requests
            .first()
            .is_none_or(|pending| pending.seat == seat)
            && let Some((offset, origin)) = rows.reveal_offset(tree, &axis, view.row_height, index)
        {
            rows.scroll_to(tree, offset, origin);
        }
        if let Some(pending) = view
            .focus_requests
            .iter_mut()
            .find(|pending| pending.seat == seat)
        {
            *pending = request;
        } else {
            view.focus_requests.push(request);
        }
        tree.request_anim_frame(surface);
        true
    }

    pub(super) fn restore_tree_item(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        request: fret_core::behaviors::LogicalFocusRestore,
    ) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let model = &view.model;
        let index = model.restore_index(
            &request.key,
            request.previous_index,
            request.previous_parent.as_deref(),
        );
        if let Some(&index) = index.and_then(|index| model.visible.get(index)) {
            let key = model.entries[index].row.key.clone();
            self.focus_tree_item(tree, request.surface, id, &key, request.seat);
        }
    }

    /// Enters the same inline editor as F2, for a row addressed by a host command.
    pub fn rename_tree_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        if !self.owns(tree, store)
            || seat != SeatId::PRIMARY
            || control.secret
            || !control.actions.contains_key(&("rename", control.root))
            || !self.focus_tree_item(tree, surface, id, key, seat)
            || self.refresh_tree_view(tree, store, id).is_err()
        {
            return false;
        }
        self.start_tree_rename(tree, surface, id, key, seat)
    }

    /// Updates the resident rows after layout, resize, scrolling, or an external value update.
    pub fn refresh_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        if let Some(pending) = &view.pending_skin
            && pending.should_retry(tree, view.row_height)
        {
            self.try_tree_view_skin(tree, store, id, pending.host, pending.skin.clone());
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let root = self.controls[id].root;
        if view
            .rename
            .as_ref()
            .is_some_and(|rename| !view.rename_is_current(tree, root, rename))
        {
            self.cancel_tree_rename(tree, id, true);
        }
        let control = self
            .controls
            .get_mut(id)
            .ok_or(TreeViewError::Unavailable)?;
        let Behavior::TreeView(view) = &mut control.behavior else {
            return Err(TreeViewError::Unavailable);
        };
        view.focus_requests.retain(|request| {
            request.is_current(tree, root) && view.model.focus_index(&request.key).is_some()
        });
        let reveal = view
            .focus_requests
            .first()
            .and_then(|request| view.model.focus_index(&request.key));
        let axis = view.axis()?;
        if let Some(rows) = &mut view.rows {
            let previous_scroll = rows.pending_scroll;
            if let Some(index) = reveal {
                rows.pending_scroll = rows
                    .reveal_offset(tree, &axis, view.row_height, index)
                    .map(|(offset, _)| offset);
            }
            let previous: SmallVec<[_; 32]> = rows.by_node.keys().copied().collect();
            let drag_kind = view.drag_kind.or(rows.skin.drag_kind);
            if rows.drag_kind != drag_kind {
                for node in rows.draggable.drain().map(|(node, _)| node) {
                    tree.set_drag_source(node, None);
                    tree.set_drop_target(node, None);
                }
                rows.drag = None;
                rows.drag_kind = drag_kind;
            }
            if let Err(error) = rows.sync(
                tree,
                store,
                &view.model,
                &axis,
                [view.row_height, view.indentation],
                view.rename.as_ref(),
            ) {
                rows.pending_scroll = previous_scroll;
                return Err(error);
            }
            for node in previous
                .into_iter()
                .filter(|node| !rows.by_node.contains_key(node))
            {
                tree.clear_logical_focus_item(node);
                self.owners.remove(&node);
            }
            for (key, parts) in &rows.live {
                if let Some(entry) = view.model.get(key)
                    && let Some(visible) = entry.visible
                {
                    tree.set_logical_focus_row(
                        parts.item,
                        root,
                        LogicalFocusRow {
                            key: key.clone(),
                            index: visible.index,
                            parent: entry.row.parent.clone(),
                        },
                    );
                }
                self.owners.extend(
                    parts
                        .nodes()
                        .map(|(part, node)| (node, PartOwner { control: id, part })),
                );
            }
            view.focus_requests.retain(|request| {
                if request.is_current(tree, root) && rows.bound_parts(tree, &request.key).is_some()
                {
                    view.active.insert(request.seat, request.key.clone());
                    false
                } else {
                    true
                }
            });
        }
        self.update_tree_hover(tree, id);
        self.project(tree, id);
        if let Some(rows) = self.tree_view_mut(id).and_then(|view| view.rows.as_mut()) {
            rows.pool.flush(tree, store)?;
        }
        self.settle_logical_focus(tree);
        Ok(())
    }

    pub(crate) fn tree_view_layout_changed(&self, tree: &UiTree) -> bool {
        self.pooled_trees
            .iter()
            .any(|&id| self.tree_view_needs_layout(tree, id))
    }

    fn tree_view_needs_layout(&self, tree: &UiTree, id: ControlId) -> bool {
        self.tree_view(id).is_some_and(|view| {
            !view.focus_requests.is_empty()
                || view.rename.as_ref().is_some_and(|rename| {
                    !view.rename_is_current(tree, self.controls[id].root, rename)
                })
                || view
                    .pending_skin
                    .as_ref()
                    .is_some_and(|pending| pending.should_retry(tree, view.row_height))
                || view.rows.as_ref().is_some_and(|rows| {
                    rows.dirty || rows.last_viewport != Some(rows.viewport(tree, view.row_height))
                })
        })
    }

    pub(crate) fn sync_tree_view_layout(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if !self.owns(tree, store) {
            return;
        }
        let mut trees: SmallVec<[_; 4]> = self.pooled_trees.iter().copied().collect();
        trees.sort_unstable();
        for id in trees {
            if self.tree_view_needs_layout(tree, id) {
                let _ = self.refresh_tree_view(tree, store, id);
            } else if let Some(rows) = self.tree_view_mut(id).and_then(|view| view.rows.as_mut()) {
                let _ = rows.pool.flush(tree, store);
            }
        }
    }

    pub(super) fn sync_tree_view(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let control = &self.controls[id];
        let mut keys = NAV_KEYS;
        keys.set(
            ControlKeys::DELETE,
            control.actions.contains_key(&("delete", control.root)),
        );
        activation(tree, control.root, FocusMode::All, keys);
        if let Some(rows) = &view.rows {
            for parts in rows.live.values() {
                activation(tree, parts.item, FocusMode::Accessibility, NAV_KEYS);
                if let Some(trigger) = parts.trigger {
                    activation(tree, trigger, FocusMode::None, ControlKeys::empty());
                }
            }
        }
    }

    pub(super) fn reconcile_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let control = &self.controls[id];
        let skin = view
            .skin_override
            .clone()
            .or_else(|| TreeViewSkin::authored(mount, store, control.root));
        let (Some(skin), Ok(host)) = (skin, self.tree_view_host(tree, mount, id)) else {
            self.retire_tree_view(tree, store, id);
            return;
        };
        if view.rows.as_ref().is_some_and(|rows| {
            rows.skin.matches(&skin)
                && rows.host == host
                && tree.parent(rows.canvas) == Some(host.content)
        }) {
            if let Some(view) = self.tree_view_mut(id) {
                view.pending_skin = None;
            }
        } else if !view
            .pending_skin
            .as_ref()
            .is_some_and(|pending| pending.host == host && pending.skin.matches(&skin))
        {
            self.try_tree_view_skin(tree, store, id, host, skin);
        }
        let _ = self.refresh_tree_view(tree, store, id);
    }

    pub(super) fn retire_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        self.pooled_trees.remove(&id);
        tree.clear_logical_focus_cursors(self.controls[id].root);
        self.cancel_tree_rename(tree, id, false);
        if let Some(view) = self.tree_view_mut(id) {
            view.pending_skin = None;
            view.focus_requests.clear();
            view.typeahead.clear();
            view.hover = None;
            view.dwell = Duration::ZERO;
            if let Some(rows) = view.rows.take() {
                for node in rows.by_node.keys() {
                    self.owners.remove(node);
                }
                rows.unmount(tree, store);
            }
        }
        self.timed.remove(&id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        let view = self.tree_view(id)?;
        if view.rename.is_some() {
            return None;
        }
        let key = if target == control.root {
            if view
                .focus_request(seat)
                .is_some_and(|request| request.is_current(tree, control.root))
                || matches!(
                    source,
                    ChangeSource::Mouse
                        | ChangeSource::Touch
                        | ChangeSource::Pen
                        | ChangeSource::Ray3D
                )
            {
                return None;
            }
            view.active_entry(&control.accepted, seat)?.row.key.clone()
        } else {
            view.row_key(target)?.clone()
        };
        let info = view.row_info(&key).filter(|info| !info.row.disabled)?;
        let root = control.root;
        match self.part_owner(target).map(|owner| owner.part) {
            Some(TRIGGER) => self.expand_tree_from_input(
                tree,
                store,
                surface,
                id,
                (&key, !info.expanded),
                seat,
                source,
            ),
            Some(INPUT) => None,
            _ => {
                let activate = view.activate_on_click
                    || matches!(
                        source,
                        ChangeSource::Keyboard
                            | ChangeSource::Gamepad
                            | ChangeSource::Programmatic
                            | ChangeSource::Agent
                    );
                let modifiers = tree.input_modifiers();
                let control = self.controls.get_mut(id)?;
                let Behavior::TreeView(view) = &mut control.behavior else {
                    return None;
                };
                view.cancel_focus_request(seat);
                view.active.insert(seat, key.clone());
                let value = view.select_value(
                    &control.value_state.accepted,
                    key.clone(),
                    seat,
                    modifiers.shift,
                    modifiers.ctrl || modifiers.meta,
                );
                let selection = self.handle(
                    tree,
                    store,
                    surface,
                    ControlInput {
                        target: root,
                        source,
                        seat,
                        event: ControlEvent::Commit(value),
                    },
                );
                let activation = activate
                    .then(|| {
                        self.emit_control_action(
                            tree,
                            id,
                            root,
                            surface,
                            seat,
                            source,
                            "activate",
                            Some(UiValue::from(key.as_str())),
                        )
                    })
                    .flatten();
                selection.or(activation)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_tree_from_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        (key, expanded): (&str, bool),
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        if !self
            .set_tree_row_expanded(tree, store, id, key, expanded)
            .ok()?
        {
            return None;
        }
        let root = self.controls[id].root;
        let payload = UiValue::Object(Arc::new(
            [
                ("key".into(), UiValue::from(key)),
                ("expanded".into(), UiValue::Bool(expanded)),
            ]
            .into(),
        ));
        self.emit_control_action(
            tree,
            id,
            root,
            surface,
            seat,
            source,
            "expand",
            Some(payload),
        )
        .or_else(|| self.tree_event_key(id, seat))
    }

    fn tree_event_key(&self, id: ControlId, seat: SeatId) -> Option<EditKey> {
        Some(EditKey {
            control: id,
            generation: self.state(id)?.generation,
            seat,
            tx: TransactionId::allocate().0,
        })
    }

    pub(super) fn semantic_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        let id = self.part_owner(request.target)?.control;
        let expanded = match request.action {
            SemanticsActions::EXPAND => true,
            SemanticsActions::COLLAPSE => false,
            _ => return None,
        };
        if !tree.can_interact_for_seat(surface, seat, request.target, Interaction::Activate) {
            return None;
        }
        let key = self.tree_view(id)?.row_key(request.target)?.clone();
        self.expand_tree_from_input(
            tree,
            store,
            surface,
            id,
            (&key, expanded),
            seat,
            ChangeSource::Programmatic,
        )
    }

    pub(super) fn route_tree_view(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
        if let Some((id, before)) = input.before.and_then(|node| self.target(input.tree, node))
            && let Some(view) = self.tree_view_mut(id)
            && view
                .focus_request(seat)
                .is_some_and(|request| !request.is_current(input.tree, before))
        {
            view.cancel_focus_request(seat);
        }
        if matches!(
            input.event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerUp { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::WindowFocus(false)
                | InputEvent::Cancel { .. }
                | InputEvent::KeyDown {
                    stroke: fret_core::KeyStroke {
                        key: KeyCode::Escape,
                        ..
                    },
                    ..
                }
        ) {
            self.route_tree_hover(input.tree);
        }
        if input.event.scroll_delta().is_some() {
            if let Some((id, _)) = input.target.and_then(|node| self.target(input.tree, node))
                && self.tree_view(id).is_some()
            {
                let _ = self.refresh_tree_view(input.tree, input.store, id);
            }
            return false;
        }
        if let Some((id, before)) = input.before.and_then(|node| self.target(input.tree, node))
            && self
                .tree_view(id)
                .and_then(|view| view.rename.as_ref())
                .is_some_and(|rename| rename.editor == before && rename.seat == seat)
        {
            let keyboard = match input.event {
                InputEvent::KeyDown {
                    stroke,
                    repeat: false,
                } if !stroke.modifiers.shortcut() => Some(&stroke.key),
                _ => None,
            };
            if !input.composing && matches!(keyboard, Some(KeyCode::Enter | KeyCode::NumpadEnter)) {
                self.commit_tree_rename(input.tree, input.store, input.surface, id, seat);
                return true;
            }
            if !input.composing
                && (keyboard == Some(&KeyCode::Escape)
                    || matches!(input.event, InputEvent::Cancel { .. }))
            {
                self.cancel_tree_rename(input.tree, id, true);
                self.project(input.tree, id);
                return true;
            }
            if input.tree.focused_for_seat(seat) != Some(before)
                || matches!(input.event, InputEvent::WindowFocus(false))
            {
                self.cancel_tree_rename(input.tree, id, false);
                self.project(input.tree, id);
            }
            return false;
        }
        if let InputEvent::PointerDown {
            id: pointer,
            button: PointerButton::Primary,
            ..
        } = *input.event
        {
            if let Some((id, node)) = input.target.and_then(|node| self.target(input.tree, node))
                && let Some(view) = self.tree_view(id)
                && let Some(key) = view.row_key(node).cloned()
                && view.row_info(&key).is_some_and(|info| !info.row.disabled)
            {
                let root = self.controls[id].root;
                let _ = input.tree.set_focus_for_seat(input.surface, seat, root);
                if let Some(view) = self.tree_view_mut(id) {
                    view.cancel_focus_request(seat);
                    view.active.insert(seat, key);
                }
                self.arm_tree_drag(input.tree, id, node, pointer);
                self.project(input.tree, id);
            }
            return false;
        }
        let Some((id, node)) = Typeahead::input_owner(
            input.tree,
            input.surface,
            input.event,
            input.before,
            input.target,
        )
        .and_then(|node| self.target(input.tree, node)) else {
            return false;
        };
        if self.tree_view(id).is_none() {
            return false;
        }
        if let Some(text) = Typeahead::input_text(input.event, input.composing) {
            return self.route_tree_typeahead(input, id, text);
        }
        let Some(key) = input.key() else {
            return false;
        };
        if key == KeyCode::Function(2) {
            return self.begin_tree_rename(input.tree, input.store, input.surface, id, seat);
        }
        if key == KeyCode::Delete {
            let control = &self.controls[id];
            let view = self.tree_view(id).expect("tree control");
            let mut keys: Vec<_> = selected_keys(&control.accepted)
                .filter(|key| view.model.indices.contains_key(*key))
                .map(UiValue::from)
                .collect();
            if keys.is_empty()
                && let Some(entry) = view.active_entry(&control.accepted, seat)
            {
                keys.push(UiValue::from(entry.row.key.as_str()));
            }
            return !keys.is_empty()
                && self
                    .emit_control_action(
                        input.tree,
                        id,
                        control.root,
                        input.surface,
                        seat,
                        ChangeSource::Keyboard,
                        "delete",
                        Some(UiValue::List(keys.into_iter().collect())),
                    )
                    .is_some();
        }
        self.navigate_tree_view(input, id, node, &key)
    }

    fn route_tree_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        text: &str,
    ) -> bool {
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        if !view.typeahead.push(Typeahead::input_time(input.tree), text) {
            return false;
        }
        let control = &self.controls[id];
        let Behavior::TreeView(view) = &control.behavior else {
            return false;
        };
        let seat = input.event.seat();
        let current = view
            .navigation_entry(input.tree, control.root, control.accepted_value(), seat)
            .and_then(|entry| entry.visible)
            .map(|visible| visible.index);
        let model = &view.model;
        let next = view.typeahead.find(model.visible.len(), current, |index| {
            let row = &model.entries[model.visible[index]].row;
            (!row.disabled).then_some(row.label.as_str())
        });
        if let Some(key) = next.and_then(|index| model.key(index)).cloned()
            && self.focus_tree_item(input.tree, input.surface, id, &key, seat)
        {
            let _ = self.refresh_tree_view(input.tree, input.store, id);
        }
        true
    }

    fn navigate_tree_view(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        node: NodeId,
        key: &KeyCode,
    ) -> bool {
        let seat = input.event.seat();
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let control = &self.controls[id];
        let entry = view.navigation_entry(input.tree, control.root, &control.accepted, seat);
        let Some(entry) = entry else {
            return false;
        };
        let Some(current) = entry.visible else {
            return false;
        };
        let enabled = &view.model.enabled;
        let next = match key {
            KeyCode::Home => enabled.first().copied(),
            KeyCode::End => enabled.last().copied(),
            KeyCode::Arrow(NavDirection::Up) => enabled
                .partition_point(|&index| index < current.index)
                .checked_sub(1)
                .and_then(|index| enabled.get(index))
                .copied(),
            KeyCode::Arrow(NavDirection::Down) => enabled
                .get(enabled.partition_point(|&index| index <= current.index))
                .copied(),
            KeyCode::Arrow(direction @ (NavDirection::Left | NavDirection::Right)) => {
                let expand = (*direction == NavDirection::Right) != rtl(input.tree, node);
                let expanded = current.end > current.index + 1;
                if expanded != expand && !entry.children.is_empty() && view.model.query.is_empty() {
                    let key = entry.row.key.clone();
                    let source = input.tree.active_input_device_for_seat(seat).source();
                    self.expand_tree_from_input(
                        input.tree,
                        input.store,
                        input.surface,
                        id,
                        (&key, expand),
                        seat,
                        source,
                    );
                    return true;
                }
                if expand {
                    entry.children.iter().find_map(|&child| {
                        let child = &view.model.entries[child];
                        child
                            .visible
                            .filter(|_| !child.row.disabled)
                            .map(|row| row.index)
                    })
                } else {
                    entry
                        .row
                        .parent
                        .as_deref()
                        .and_then(|parent| view.model.visible_ancestor(parent))
                        .and_then(|parent| parent.visible)
                        .map(|parent| parent.index)
                }
            }
            _ => return false,
        };
        if let Some(key) = next.and_then(|index| view.model.key(index)).cloned()
            && self.focus_tree_item(input.tree, input.surface, id, &key, seat)
        {
            let _ = self.refresh_tree_view(input.tree, input.store, id);
        }
        true
    }

    fn begin_tree_rename(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let key = view
            .focus_request(seat)
            .filter(|request| request.is_current(tree, control.root))
            .map(|request| &request.key)
            .or_else(|| {
                view.active_entry(&control.accepted, seat)
                    .map(|entry| &entry.row.key)
            });
        let Some(key) = key.cloned() else {
            return false;
        };
        self.rename_tree_row(tree, store, surface, id, &key, seat)
    }

    fn start_tree_rename(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let Some(row) = view
            .row(key)
            .filter(|row| view.active.get(&seat) == Some(&row.key))
        else {
            return false;
        };
        let Some(editor) = view
            .rows
            .as_ref()
            .and_then(|rows| rows.bound_parts(tree, &row.key))
            .and_then(|parts| parts.input)
        else {
            return false;
        };
        let Some(token) = view.slot_token(&row.key) else {
            return false;
        };
        if tree.semantic_flags(editor).contains(SemanticsFlags::SECRET) {
            return false;
        }
        let config = tree
            .text_edit(editor)
            .and_then(|edit| edit.config())
            .unwrap_or_default()
            .with(|config| {
                config.multiline = false;
                config.clear_on_escape = false;
                config.select_all_on_focus = true;
            });
        tree.set_text_input(editor, Some(config));
        activation(tree, editor, FocusMode::All, ControlKeys::empty());
        let _ = tree
            .node_mut(editor)
            .and_then(|mut node| node.set_text(row.label.as_str()));
        let key = row.key.clone();
        let presenting = presenting_root(tree, self.controls[id].root);
        if let Some(view) = self.tree_view_mut(id) {
            view.rename = Some(Rename {
                key,
                editor,
                token,
                seat,
                surface,
                presenting,
            });
        }
        self.project(tree, id);
        if !tree.set_focus_for_seat(surface, seat, editor) {
            self.cancel_tree_rename(tree, id, false);
            self.project(tree, id);
            return false;
        }
        true
    }

    pub(super) fn cancel_tree_rename(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        restore_focus: bool,
    ) {
        let Some(view) = self.tree_view_mut(id) else {
            return;
        };
        let Some(rename) = view.rename.take() else {
            return;
        };
        view.invalidate_rows();
        let live = view.rename_binding_is_live(tree, &rename);
        if live {
            let _ = tree.cancel_text_editing(rename.editor);
        }
        let root = self.controls[id].root;
        if restore_focus
            && rename.presenting == presenting_root(tree, root)
            && tree.window_has_focus(rename.surface)
            && tree
                .focused_for_seat(rename.seat)
                .is_none_or(|node| live && node == rename.editor)
        {
            let _ = tree.set_focus_for_seat(rename.surface, rename.seat, root);
        }
        tree.request_anim_frame(rename.surface);
    }

    fn commit_tree_rename(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
    ) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let Some(rename) = &view.rename else {
            return;
        };
        let Some(control) = self.state(id) else {
            return;
        };
        if !control.secret
            && surface == rename.surface
            && view.rename_is_current(tree, control.root, rename)
            && !tree
                .semantic_flags(rename.editor)
                .contains(SemanticsFlags::SECRET)
            && let Some(info) = view.row_info(&rename.key).filter(|info| !info.row.disabled)
            && let Some(edit) = tree.text_edit(rename.editor)
            && edit.draft() != info.row.label.as_str()
            && let Some(&action) = control.actions.get(&("rename", control.root))
        {
            let payload = UiValue::Object(Arc::new(
                [
                    ("key".into(), UiValue::from(rename.key.as_str())),
                    ("label".into(), UiValue::from(edit.draft())),
                ]
                .into_iter()
                .collect(),
            ));
            let action = UiAction::Trigger {
                source: rename.editor,
                action,
                payload: Some(payload),
                source_kind: ChangeSource::Keyboard,
                seat,
                surface: tree.surface_origin(surface),
                tx: TransactionId::allocate(),
                point: None,
                command_context: None,
            };
            if let Some(action) = view
                .guard_action(tree, store, action)
                .and_then(|action| view.validate_action(tree, action))
            {
                tree.emit_action(action);
            }
        }
        self.cancel_tree_rename(tree, id, true);
        self.project(tree, id);
    }

    /// Composes the tree's logical cycle policy with any caller-provided drop policy.
    pub fn tree_view_allows_drop(
        &self,
        tree: &UiTree,
        source: Option<NodeId>,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        let tree_owner = |node| {
            let owner = self.part_owner(node).filter(|owner| owner.part == ITEM)?;
            let view = self.tree_view(owner.control)?;
            (view.rows.as_ref()?.drag_kind == Some(payload.kind)).then_some(owner.control)
        };
        let from_view = source.and_then(tree_owner);
        let to_view = tree_owner(target);
        if from_view.is_none() && to_view.is_none() {
            return true;
        }
        let Some((source, id)) = source.zip(to_view).filter(|(_, id)| from_view == Some(*id))
        else {
            return false;
        };
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let Some((drag, to)) = view
            .rows
            .as_ref()
            .and_then(|rows| rows.drag.as_ref())
            .zip(view.row_key(target))
        else {
            return false;
        };
        tree.kind(source).is_some()
            && drag.source == source
            && view.accepts_slot_token(drag.token)
            && view
                .row_key(source)
                .is_some_and(|key| view.model.focus_index(key).is_some())
            && view.model.focus_index(to).is_some()
            && payload.text == drag.payload.text
            && payload.handles == drag.payload.handles
            && drag.allows(&view.model, to, zone)
    }

    pub(super) fn emit_tree_drop(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        action_start: usize,
    ) {
        let drop = tree
            .pending_actions()
            .get(action_start..)
            .unwrap_or_default()
            .iter()
            .find_map(|action| {
                let UiAction::DragDrop {
                    source: Some(source),
                    target,
                    payload,
                    zone,
                    source_kind,
                    ..
                } = action
                else {
                    return None;
                };
                let id = self.part_owner(*target)?.control;
                let control = self.state(id)?;
                let view = self.tree_view(id)?;
                if !control.actions.contains_key(&("drop", control.root))
                    || !self.tree_view_allows_drop(tree, Some(*source), *target, payload, *zone)
                {
                    return None;
                }
                let drag = view.rows.as_ref()?.drag.as_ref()?;
                let to = view.row_key(*target)?;
                let zone = match zone {
                    DropZone::Inside => "inside",
                    DropZone::Before => "before",
                    DropZone::After => "after",
                };
                let value = UiValue::Object(Arc::new(
                    [
                        (
                            "sources".into(),
                            UiValue::List(
                                drag.keys
                                    .iter()
                                    .map(|key| UiValue::from(key.as_str()))
                                    .collect(),
                            ),
                        ),
                        ("target".into(), UiValue::from(to.as_str())),
                        ("zone".into(), UiValue::from(zone)),
                    ]
                    .into(),
                ));
                Some((id, control.root, *source_kind, value))
            });
        if let Some((id, root, source, value)) = drop {
            self.emit_control_action(tree, id, root, surface, seat, source, "drop", Some(value));
        }
    }

    fn route_tree_hover(&mut self, tree: &mut UiTree) {
        let affected: SmallVec<[_; 2]> = self
            .timed
            .iter()
            .copied()
            .filter(|&id| self.tree_view(id).is_some())
            .collect();
        for id in affected {
            if self.update_tree_hover(tree, id) {
                self.project(tree, id);
            }
        }
    }

    fn arm_tree_drag(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        node: NodeId,
        pointer: PointerId,
    ) {
        if tree.drag_session().is_some()
            || !tree
                .pointer_capture(pointer)
                .is_some_and(|capture| within(tree, capture.target, node))
        {
            return;
        }
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        let Some(rows) = &mut view.rows else {
            return;
        };
        let (Some(&token), Some(kind), Some(key)) = (
            rows.draggable.get(&node),
            rows.drag_kind,
            rows.by_node.get(&node),
        ) else {
            return;
        };
        let selected: FxHashSet<_> = selected_keys(&control.value_state.accepted).collect();
        let mut keys = SmallVec::<[RowKey; 2]>::new();
        let mut payload = if selected.len() > 1 && selected.contains(key.as_str()) {
            // Multi-row handles index the model at press time. Keep their keys for the lifetime of the drag.
            DragPayload::with_handles(
                kind,
                view.model.preorder.iter().copied().filter_map(|index| {
                    let key = &view.model.entries[index].row.key;
                    if selected.contains(key.as_str()) {
                        keys.push(key.clone());
                        Some(index as u64)
                    } else {
                        None
                    }
                }),
            )
        } else {
            keys.push(key.clone());
            DragPayload::new(kind, tree.semantics_id(node))
        };
        if let [handle] = payload.handles.as_mut_slice() {
            *handle = tree.semantics_id(node);
        }
        payload.text = Some(key.clone());
        if payload.handles.len() > 1 {
            tree.set_drag_source(node, Some(payload.clone()));
        }
        // Arm the logical targets before the first move can start and pick the drag.
        rows.drag = Some(RowDrag {
            pointer,
            source: node,
            token,
            keys,
            payload,
        });
        rows.register_drop_targets(tree, &view.model);
        self.timed.insert(id);
    }

    fn update_tree_hover(&mut self, tree: &mut UiTree, id: ControlId) -> bool {
        let armed = self.tree_view_mut(id).is_some_and(|view| {
            let Some(rows) = &mut view.rows else {
                return false;
            };
            if let Some(drag) = rows.drag.as_ref().filter(|drag| {
                !rows.pool.accepts_slot_token(drag.token)
                    || !(tree.drag_source_active(drag.source)
                        || tree
                            .pointer_capture(drag.pointer)
                            .is_some_and(|capture| within(tree, capture.target, drag.source)))
            }) {
                if drag.payload.handles.len() > 1
                    && rows.draggable.get(&drag.source) == Some(&drag.token)
                {
                    let mut payload =
                        DragPayload::new(drag.payload.kind, tree.semantics_id(drag.source));
                    payload.text = drag.payload.text.clone();
                    tree.set_drag_source(drag.source, Some(payload));
                }
                rows.drag = None;
                rows.register_drop_targets(tree, &view.model);
            }
            rows.drag.is_some()
        });
        let candidate = self.tree_view(id).and_then(|view| {
            let armed = view.rows.as_ref()?.drag.as_ref()?;
            let drag = tree.drag_session().filter(|drag| {
                drag.origin().tree == tree.id() && drag.pointer() == armed.pointer && drag.is_live()
            })?;
            let (node, zone) = tree.drag_over()?;
            let to = view.row_key(node)?;
            if !self.tree_view_allows_drop(tree, Some(armed.source), node, drag.payload(), zone)
                || !tree.drag_source_active(armed.source)
            {
                return None;
            }
            Some(DropHover {
                source: armed.token,
                target: view.slot_token(to)?,
                node,
                zone,
            })
        });
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        let changed = view.hover != candidate;
        if changed {
            view.hover = candidate;
            view.dwell = Duration::ZERO;
        }
        if armed || candidate.is_some() {
            self.timed.insert(id);
        } else {
            self.timed.remove(&id);
        }
        changed
    }

    pub(super) fn advance_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        if self.update_tree_hover(tree, id) {
            self.project(tree, id);
            return;
        }
        let Some(view) = self.tree_view_mut(id) else {
            return;
        };
        let Some(hover) = view.hover.filter(|hover| hover.zone == DropZone::Inside) else {
            return;
        };
        let Some(key) = view
            .row_key(hover.node)
            .filter(|key| view.slot_token(key) == Some(hover.target))
            .cloned()
        else {
            return;
        };
        if !view.model.query.is_empty()
            || view
                .model
                .get(&key)
                .is_none_or(|entry| entry.row.expanded || entry.children.is_empty())
        {
            return;
        }
        view.dwell = view.dwell.saturating_add(elapsed);
        if view.dwell >= AUTO_EXPAND {
            view.dwell = Duration::ZERO;
            let _ = self.set_tree_row_expanded(tree, store, id, &key, true);
        }
    }
}
