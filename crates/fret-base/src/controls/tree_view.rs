use std::{
    fmt,
    iter::successors,
    marker::PhantomData,
    ops::{Deref, Range},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use fret_core::{
    ChangeReason, ChangeSource, CollectionTopology, EditPhase, FocusMode, InputEvent,
    ItemEligibility, KeyCode, NavDelegate, NavDirection, NodeId, NodeKind, NodeStyle, OccupantId,
    PointerFilter, PointerId, PseudoState, SeatId, SeatSelectionCursor, SelectionCore,
    SelectionDelta, TransactionId, TransferDropValidator, UiAction, UiTree,
    behaviors::{Interaction, LogicalFocusRow, RowKey as TextRowKey, SelectionMode},
    input::{
        ControlKeys, DragAxis, DragKindId, DragPayload, DragPreview, DropTarget, DropZone,
        DropZones, GestureId, GestureSpec, InputDeviceId, PointerButton, PointerCapture,
        PointerLockCursor, PointerSequenceKey,
    },
    layout::{Length, Overflow, OverflowAnchor, Position},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    BlueprintError, DataStore, GuardedRowAction, PathId, SandboxTags, SlotToken, UiValue,
    ValueKind, VirtualRowPool, VirtualRowPoolError,
    patch::{
        CompiledModule, ControllerAnchor, MountedBlueprint, PreparedRowPoolMount,
        PreparedRowPoolReload, PreparedRowWindow, ResidentMountCandidate, RowTemplateCandidate,
    },
    schema::{PartSpec, PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BaseRuntime, ControlState, RoutedInput,
    collection::{
        KeyOrder, ordered_selection, prepare_range_cursor, repair_selection_endpoints, row_keys,
        same_selection, sync_selection_readback,
    },
    input::pointer_segment_crossing,
    presenting_root, rtl, within,
};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlProjector, ControlSpec, EditKey, EditOrigin,
    EditProposal, PartCardinality as Count, PartId, PartOwner, PortKind, RowKey, Typeahead,
    controls::{Behavior, drag_number::scalar},
    fuzzy::{FuzzyMatch, fuzzy_match},
    projector::{Projection, activation},
    registry::{CONTENT, INPUT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::PointerContact,
    spec::ControlPortSpec,
    virtual_axis::{
        ReadingAnchor, ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis,
        VirtualFocus, VirtualFocusOutcome, VirtualFocusRequest, VirtualPlan, VirtualRange,
    },
};

const ROW_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const INDENT: PartId = PartId("indent");
const TOGGLE: PartId = PartId("toggle");
const TREE_PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(CONTENT.0, Count::One),
    ControlPartSpec::new(ITEM.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDENT.0, Count::ZeroOrMore),
    ControlPartSpec::new(INPUT.0, Count::ZeroOrMore),
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrMore),
    ControlPartSpec::new(TOGGLE.0, Count::ZeroOrMore),
];
const TREE_SCHEMA: [PartSpec; 6] = schema_parts(TREE_PARTS);
const ROW_FIELDS: [&str; 2] = ["row_key", "label"];
const AUTO_EXPAND: Duration = Duration::from_millis(500);
const NAV_KEYS: ControlKeys = ControlKeys::HORIZONTAL
    .union(ControlKeys::VERTICAL)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::PAGE)
    .union(ControlKeys::ASTERISK)
    .union(ControlKeys::SELECT_ALL)
    .union(ControlKeys::ALT_UP)
    .union(ControlKeys::ALT_DOWN)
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
        action_port("toggle"),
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
        PropSpec::new("swipe-toggle", PropType::Bool),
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
        project(Some(TOGGLE), Role::CheckBox, PseudoState::empty(), &[]),
    ],
};

const TREE_LEAF: ControlSpec = ControlSpec {
    projections: &[project(
        Some(ITEM),
        Role::TreeItem,
        PseudoState::SELECTED.union(PseudoState::DISABLED),
        ROW_OUTPUTS,
    )],
    ..TREE_VIEW
};

/// A row in caller-supplied sibling order. Keys are unique across the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow<Key = TextRowKey> {
    pub key: Key,
    pub label: SmolStr,
    pub parent: Option<Key>,
    pub expanded: bool,
    pub disabled: bool,
}

impl TreeRow {
    pub fn new(key: impl Into<TextRowKey>, label: impl Into<SmolStr>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            parent: None,
            expanded: false,
            disabled: false,
        }
    }

    /// Builds a row whose key and parent use the typed row-key domain.
    pub fn new_typed(key: impl Into<RowKey>, label: impl Into<SmolStr>) -> TreeRow<RowKey> {
        TreeRow {
            key: key.into(),
            label: label.into(),
            parent: None,
            expanded: false,
            disabled: false,
        }
    }
}

/// The fixed-topology template must declare writable local `row_key` and `label`
/// fields and one `item` part. Use `RowKey` for typed keys or `String` for a
/// legacy text projection. Optional `trigger`, `toggle` and plain-text `input`
/// parts are descendants of `item`. Bind `checked` on `toggle` to the current value.
/// The parent document supplies a `content` host slot in a vertical scroll viewport
/// and may bind `on rename(request)` or `on toggle(request)` on `tree_view`.
#[derive(Debug, Clone)]
pub struct TreeViewSkin {
    module: Arc<CompiledModule>,
    template: SmolStr,
    capacity: Option<usize>,
    overscan: usize,
    drag_kind: Option<DragKindId>,
}

impl TreeViewSkin {
    const DEFAULT_ROW_BUDGET: usize = 32;

    /// Sets a hard cap that must cover visible and pinned rows. Remaining slots
    /// are available for overscan.
    pub fn new(module: Arc<CompiledModule>, template: impl Into<SmolStr>, capacity: usize) -> Self {
        Self {
            module,
            template: template.into(),
            capacity: Some(capacity),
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
        Self::from_properties(
            mount.module(),
            |name| mount.active_prop(store, root, name),
            |name| mount.resolve_entry_template(root, name),
        )
    }

    fn from_properties<'a>(
        module: &Arc<CompiledModule>,
        mut property: impl FnMut(&str) -> Option<UiValue>,
        resolve: impl FnOnce(&str) -> Option<&'a str>,
    ) -> Option<Self> {
        let name = property("row-template")?;
        let name = name.as_str()?;
        if name.trim().is_empty() {
            return None;
        }
        let template = resolve(name)?;
        let mut integer = |prop| property(prop).and_then(|value| value.as_i64());
        let capacity = integer("row-capacity")
            .map(|value| usize::try_from(value.max(1)).unwrap_or(usize::MAX));
        let overscan = usize::try_from(integer("row-overscan").unwrap_or(2).max(0))
            .unwrap_or(usize::MAX)
            .min(capacity.unwrap_or(Self::DEFAULT_ROW_BUDGET) - 1);
        Some(Self {
            module: Arc::clone(module),
            template: template.into(),
            capacity,
            overscan,
            drag_kind: None,
        })
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.shares_pool_layout(other)
            && self.overscan == other.overscan
            && self.drag_kind == other.drag_kind
    }

    fn shares_pool_layout(&self, other: &Self) -> bool {
        self.template == other.template && self.capacity == other.capacity
    }
}

fn row_height(value: Option<&UiValue>) -> f32 {
    value
        .and_then(scalar)
        .map(|value| value as f32)
        .filter(|height| height.is_finite() && *height > 0.0)
        .unwrap_or(24.0)
}

fn plan_tree_window(
    axis: &VirtualAxis,
    offset: f64,
    extent: f64,
    skin: &TreeViewSkin,
    pins: &[usize],
) -> Result<VirtualPlan, VirtualRowPoolError> {
    let frame = axis.begin_frame(offset, extent, ScrollAnchor::Start);
    let capacity = skin.capacity.unwrap_or(TreeViewSkin::DEFAULT_ROW_BUDGET);
    match axis.plan_budgeted(&frame, skin.overscan, &[], pins, capacity) {
        Ok(plan) => Ok(plan),
        Err(_) if skin.capacity.is_none() => Ok(axis.plan(&frame, 0, &[], pins)),
        Err(_) => Err(VirtualRowPoolError::Capacity(capacity)),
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
            Self::DuplicateKey(key) => write!(formatter, "duplicate tree row key {key:?}"),
            Self::MissingParent(key) => write!(formatter, "tree row parent {key:?} does not exist"),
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

fn pool_admission_error(error: VirtualRowPoolError) -> BlueprintError {
    match error {
        VirtualRowPoolError::Blueprint(error) => error,
        error => BlueprintError::new(Default::default(), error.to_string()),
    }
}

fn tree_admission_error(error: TreeViewError) -> BlueprintError {
    match error {
        TreeViewError::Pool(error) => pool_admission_error(error),
        error => BlueprintError::new(Default::default(), error.to_string()),
    }
}

/// A vertical guide segment in a row. Coordinates are fractions of the row's height.
#[derive(Debug, Clone, PartialEq)]
pub struct IndentGuideSpan {
    pub ancestor: TextRowKey,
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
    pub key: TextRowKey,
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
    key: RowKey,
    name_revision: u64,
    parent: Option<usize>,
    children: Vec<usize>,
    depth: usize,
    preorder: usize,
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
    query: SmolStr,
}

impl Model {
    fn new<Key: Into<RowKey>>(
        rows: impl IntoIterator<Item = TreeRow<Key>>,
    ) -> Result<Self, TreeViewError> {
        let mut model = Self::default();
        let mut parents = Vec::new();
        for row in rows {
            let key = row.key.into();
            if model
                .indices
                .insert(key.clone(), model.entries.len())
                .is_some()
            {
                return Err(TreeViewError::DuplicateKey(key));
            }
            let parent = row.parent.map(Into::into);
            model.entries.push(Entry {
                row: TreeRow {
                    key: key.focus_key(),
                    label: row.label,
                    parent: parent.as_ref().map(RowKey::focus_key),
                    expanded: row.expanded,
                    disabled: row.disabled,
                },
                key,
                name_revision: 0,
                parent: None,
                children: Vec::new(),
                depth: 0,
                preorder: 0,
                matched: None,
                kept: true,
                visible: None,
            });
            parents.push(parent);
        }
        for (index, parent) in parents.into_iter().enumerate() {
            if let Some(key) = parent {
                let parent = model
                    .indices
                    .get(&key)
                    .copied()
                    .ok_or(TreeViewError::MissingParent(key))?;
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
            entries[index].preorder = model.preorder.len();
            pending.extend(entries[index].children.iter().rev().copied());
            model.preorder.push(index);
        }
        if model.preorder.len() != model.entries.len() {
            return Err(TreeViewError::Cycle);
        }
        model.rebuild();
        Ok(model)
    }

    fn get(&self, key: &RowKey) -> Option<&Entry> {
        Some(&self.entries[*self.indices.get(key)?])
    }

    fn get_address(&self, key: &str) -> Option<&Entry> {
        self.get(&RowKey::from_focus_key(key)?)
    }

    fn focus_index(&self, key: &RowKey) -> Option<usize> {
        let entry = self.get(key).filter(|entry| !entry.row.disabled)?;
        Some(entry.visible?.index)
    }

    fn restore_index(
        &self,
        key: &RowKey,
        previous: usize,
        parent: Option<&RowKey>,
    ) -> Option<usize> {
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
            .map(|&entry| &self.entries[entry].key)
    }

    fn nearest_index(&self, old_order: &[RowKey], index: usize, enabled: bool) -> Option<usize> {
        let (before, after) = old_order.split_at(index.min(old_order.len()));
        let mut before = before.iter().rev();
        let mut after = after.iter();
        for _ in 0..old_order.len() {
            for key in after.next().into_iter().chain(before.next()) {
                if let Some(entry) = self.get(key)
                    && (!enabled || !entry.row.disabled)
                    && let Some(visible) = entry.visible
                {
                    return Some(visible.index);
                }
            }
        }
        None
    }

    fn visible_ancestor(&self, key: &RowKey) -> Option<&Entry> {
        successors(self.get(key), |entry| {
            entry.parent.map(|index| &self.entries[index])
        })
        .find(|entry| entry.visible.is_some() && !entry.row.disabled)
    }

    fn can_drop(&self, from: &RowKey, to: &RowKey, zone: DropZone) -> bool {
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

struct TreeTopology<'a> {
    model: &'a Model,
    mounted: Option<(&'a UiTree, &'a Rows)>,
}

impl TreeTopology<'_> {
    fn keys_in(&self, range: Range<usize>) -> impl DoubleEndedIterator<Item = &RowKey> {
        self.model.visible[range]
            .iter()
            .map(|&index| &self.model.entries[index].key)
    }

    fn focusable(&self, key: &RowKey) -> bool {
        self.eligibility(key).is_focusable()
    }

    fn live_flags(&self, key: &RowKey) -> Option<SemanticsFlags> {
        let (tree, rows) = self.mounted?;
        Some(tree.semantic_flags(rows.bound_parts(tree, key)?.item))
    }

    fn live_model_row(&self, key: &RowKey) -> bool {
        self.model.focus_index(key).is_some()
            && self.live_flags(key).is_none_or(|flags| {
                !flags.intersects(SemanticsFlags::DISABLED | SemanticsFlags::HIDDEN)
            })
    }

    fn focusable_ancestor(&self, entry: &Entry) -> Option<&Entry> {
        successors(self.model.get(&entry.key), |entry| {
            entry.parent.map(|index| &self.model.entries[index])
        })
        .find(|entry| self.focusable(&entry.key))
    }

    fn drag_keys(&self, key: &RowKey, selection: &SelectionCore<RowKey>) -> SmallVec<[RowKey; 2]> {
        if !self.live_model_row(key) {
            return SmallVec::new();
        }
        if selection.len() < 2 || !selection.contains(key) {
            return std::iter::once(key.clone()).collect();
        }
        let model = self.model;
        let selected = |key: &RowKey| selection.contains(key) && self.live_model_row(key);
        model
            .preorder
            .iter()
            .filter_map(|&index| {
                let entry = &model.entries[index];
                (selected(&entry.key)
                    && !successors(entry.parent, |&index| model.entries[index].parent)
                        .any(|parent| selected(&model.entries[parent].key)))
                .then(|| entry.key.clone())
            })
            .collect()
    }
}

impl CollectionTopology<RowKey> for TreeTopology<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        let Some(entry) = self.model.get(key) else {
            return ItemEligibility::empty();
        };
        let mut flags = ItemEligibility::EXISTS;
        if entry.visible.is_some() {
            let live = self.live_flags(key);
            let visible = live.is_none_or(|flags| !flags.contains(SemanticsFlags::HIDDEN));
            let enabled = visible
                && !entry.row.disabled
                && live.is_none_or(|flags| !flags.contains(SemanticsFlags::DISABLED));
            flags.set(ItemEligibility::VISIBLE, visible);
            flags.set(
                ItemEligibility::FOCUSABLE | ItemEligibility::SELECTABLE,
                enabled,
            );
        }
        flags
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.keys_in(0..self.model.visible.len())
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        Some(self.model.get(key)?.visible?.index)
    }

    fn range<'a>(&'a self, anchor: &RowKey, head: &RowKey) -> impl Iterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        let range = self
            .presentation_index(anchor)
            .zip(self.presentation_index(head))
            .map_or(0..0, |(start, end)| start.min(end)..start.max(end) + 1);
        self.keys_in(range)
    }
}

#[derive(Default)]
struct TreeNavigation<'model>(PhantomData<&'model Model>);

impl<'model> NavDelegate<RowKey> for TreeNavigation<'model> {
    type Topology = TreeTopology<'model>;

    fn navigate<'a>(
        &self,
        topology: &'a Self::Topology,
        from: Option<&RowKey>,
        direction: NavDirection,
    ) -> Option<&'a RowKey> {
        let index = from.and_then(|key| topology.presentation_index(key));
        let len = topology.model.visible.len();
        match direction {
            NavDirection::Up => topology
                .keys_in(0..index.unwrap_or(len))
                .rfind(|key| topology.focusable(key)),
            NavDirection::Down => topology
                .keys_in(index.map_or(0, |index| index + 1)..len)
                .find(|key| topology.focusable(key)),
            _ => None,
        }
    }
}

fn tree_drop_value(keys: &[RowKey], target: &RowKey, zone: DropZone) -> UiValue {
    let zone = match zone {
        DropZone::Inside => "inside",
        DropZone::Before => "before",
        DropZone::After => "after",
    };
    UiValue::Object(Arc::new(
        [
            (
                "sources".into(),
                UiValue::List(keys.iter().map(RowKey::to_value).collect()),
            ),
            ("target".into(), target.to_value()),
            ("zone".into(), UiValue::from(zone)),
        ]
        .into(),
    ))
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
    toggle: Option<NodeId>,
}

impl RowParts {
    fn validate(
        store: &mut DataStore,
        template: RowTemplateCandidate<'_>,
    ) -> Result<(), TreeViewError> {
        let part = |role: PartId| {
            let mut nodes = template.parts().filter(|node| node.name() == role.0);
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
        for role in [INDENT, TRIGGER, INPUT, TOGGLE] {
            if let Some(node) = part(role)? {
                if !node.is_within(&item) {
                    return Err(TreeViewError::RowPart {
                        name: role.0,
                        requirement: "must be inside `item`",
                    });
                }
                if role == INPUT && !node.is_unbound_text(store) {
                    return Err(TreeViewError::RowPart {
                        name: INPUT.0,
                        requirement: "must be unbound, unmasked text",
                    });
                }
            }
        }
        Ok(())
    }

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
        let toggle = part(TOGGLE)?;
        for (role, node) in [
            (INDENT, indent),
            (TRIGGER, trigger),
            (INPUT, input),
            (TOGGLE, toggle),
        ] {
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
            toggle,
        })
    }

    fn nodes(self) -> impl Iterator<Item = (PartId, NodeId)> {
        [
            (ITEM, Some(self.item)),
            (INDENT, self.indent),
            (TRIGGER, self.trigger),
            (INPUT, self.input),
            (TOGGLE, self.toggle),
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
    drags: Vec<RowDrag>,
    swipe: Option<RowSwipe>,
    window: Vec<usize>,
    last_viewport: Option<(f64, f64, f64)>,
    failed_window: Option<FailedWindow>,
    model_revision: u64,
    dirty: bool,
    pending_scroll: Option<f64>,
    binding_layout: FxHashMap<RowKey, (SlotToken, u64)>,
    string_row_key: bool,
    sticky: Option<StickyParent>,
}

pub(super) struct TreeViewPoolReload {
    control: ControlId,
    skin: TreeViewSkin,
    prepared: ResidentPoolUpdate,
}

pub(super) type TreeViewPoolReloads = SmallVec<[TreeViewPoolReload; 2]>;

enum ResidentPoolUpdate {
    Source(PreparedRowPoolReload),
    Window {
        prepared: Box<PreparedRowWindow<RowKey>>,
        indices: Vec<usize>,
        string_row_key: bool,
        axis: VirtualAxis,
    },
}

pub(super) struct TreeViewPoolMount {
    anchor: ControllerAnchor,
    previous: Option<ControlId>,
    skin: TreeViewSkin,
    window: Option<NewTreePool>,
}

struct NewTreePool {
    pool: VirtualRowPool<RowKey>,
    prepared: PreparedRowPoolMount<RowKey>,
    indices: Vec<usize>,
}

pub(super) type TreeViewPoolMounts = SmallVec<[TreeViewPoolMount; 2]>;

impl TreeViewPoolReload {
    pub(super) fn closing_layers(&self) -> impl Iterator<Item = NodeId> + '_ {
        let (source, window) = match &self.prepared {
            ResidentPoolUpdate::Source(plan) => (Some(plan), None),
            ResidentPoolUpdate::Window { prepared, .. } => (None, Some(prepared)),
        };
        source
            .into_iter()
            .flat_map(PreparedRowPoolReload::closing_layers)
            .chain(window.into_iter().flat_map(|plan| plan.closing_layers()))
    }
}

#[derive(Debug)]
struct FailedWindow {
    viewport: (f64, f64, f64),
    capacity: usize,
    model_revision: u64,
    pinned: SmallVec<[usize; 2]>,
    focus_sequence: Option<u64>,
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
    baseline: SmolStr,
    name_revision: u64,
    editor: NodeId,
    token: SlotToken,
    seat: SeatId,
    surface: NodeId,
    presenting: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DropHover {
    target: SlotToken,
    node: NodeId,
    zone: DropZone,
}

impl DropHover {
    fn expand_key<'a>(
        self,
        model: &Model,
        by_node: &'a FxHashMap<NodeId, RowKey>,
    ) -> Option<&'a RowKey> {
        if self.zone != DropZone::Inside || !model.query.is_empty() {
            return None;
        }
        let key = by_node.get(&self.node)?;
        let entry = model.get(key)?;
        (!entry.row.expanded && !entry.children.is_empty()).then_some(key)
    }
}

#[derive(Debug)]
struct RowDrag {
    surface: NodeId,
    contact: PointerContact,
    source: OccupantId,
    token: SlotToken,
    keys: SmallVec<[RowKey; 2]>,
    payload: DragPayload,
    validation: Arc<Mutex<Option<RowDropValidation>>>,
    transfer: Option<PointerSequenceKey>,
    hover: Option<DropHover>,
    dwell: Duration,
}

#[derive(Debug)]
struct RowSwipe {
    contact: PointerContact,
    surface: NodeId,
    source: OccupantId,
    slot: SlotToken,
    gesture: GestureId,
    checked: bool,
    last: [f32; 2],
    // Use business keys so a row that comes back into the window stays visited.
    visited: SmallVec<[RowKey; 4]>,
}

impl RowSwipe {
    fn has_capture(&self, tree: &UiTree) -> bool {
        let (device, pointer) = self.contact;
        tree.pointer_gesture_for_device(self.surface, device, pointer, PointerButton::Primary)
            == Some(self.gesture)
            && tree
                .pointer_capture_for_device(device, pointer)
                .is_some_and(|capture| capture.target == self.source.node)
    }

    fn is_current(&self, tree: &UiTree, pool: &VirtualRowPool<RowKey>) -> bool {
        self.source.is_live_in(tree)
            && pool.accepts_slot_token_in(tree, self.slot)
            && self.has_capture(tree)
    }
}

impl RowDrag {
    fn is_current(&self, tree: &UiTree, pool: &VirtualRowPool<RowKey>) -> bool {
        let (device, pointer) = self.contact;
        self.source.is_live_in(tree)
            && pool.accepts_slot_token_in(tree, self.token)
            && (self.transfer.is_some() && tree.drag_source_active(self.source.node)
                || tree
                    .pointer_capture_for_device(device, pointer)
                    .is_some_and(|capture| within(tree, capture.target, self.source.node)))
    }

    fn allows(&self, tree: &UiTree, target: NodeId, zone: DropZone) -> bool {
        validate_row_drop(&self.validation, tree, Some(self.source.node), target, zone)
    }
}

#[derive(Debug, Clone, Copy)]
struct DropRow {
    slot: OccupantId,
    item: OccupantId,
}

impl DropRow {
    fn is_eligible(self, tree: &UiTree, canvas: NodeId) -> bool {
        self.slot.is_live_in(tree)
            && self.item.is_live_in(tree)
            && tree.parent(self.slot.node) == Some(canvas)
            && within(tree, self.item.node, self.slot.node)
            && !tree
                .semantic_flags(self.item.node)
                .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    }
}

#[derive(Debug)]
struct RowDropValidation {
    source: OccupantId,
    canvas: NodeId,
    members: SmallVec<[DropRow; 2]>,
    targets: FxHashMap<NodeId, (DropRow, bool, bool)>,
}

fn validate_row_drop(
    validation: &Mutex<Option<RowDropValidation>>,
    tree: &UiTree,
    source: Option<NodeId>,
    target: NodeId,
    zone: DropZone,
) -> bool {
    let validation = validation.lock().unwrap_or_else(|error| error.into_inner());
    let Some(validation) = validation.as_ref().filter(|validation| {
        source == Some(validation.source.node) && validation.source.is_live_in(tree)
    }) else {
        return false;
    };
    validation
        .targets
        .get(&target)
        .is_some_and(|&(row, inside, sibling)| {
            (match zone {
                DropZone::Inside => inside,
                DropZone::Before | DropZone::After => sibling,
            }) && row.is_eligible(tree, validation.canvas)
                && validation
                    .members
                    .iter()
                    .all(|row| row.is_eligible(tree, validation.canvas))
        })
}

#[derive(Clone, Copy)]
struct TreeDragSample<'a> {
    surface: NodeId,
    device: InputDeviceId,
    event: &'a InputEvent,
}

impl TreeDragSample<'_> {
    fn matches(self, drag: &RowDrag) -> bool {
        self.surface == drag.surface
            && self
                .event
                .pointer_id()
                .is_none_or(|pointer| (self.device, pointer) == drag.contact)
    }
}

enum TreeAxis {
    Uniform(VirtualAxis),
    Measured(Arc<VirtualAxis>),
}

impl Deref for TreeAxis {
    type Target = VirtualAxis;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Uniform(axis) => axis,
            Self::Measured(axis) => axis,
        }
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
    row_heights: FxHashMap<RowKey, f32>,
    variable_axis: OnceLock<Option<Arc<VirtualAxis>>>,
    indentation: f32,
    drag_kind: Option<DragKindId>,
    focus_requests: VirtualFocus<RowKey>,
    selection: SelectionCore<RowKey>,
    selection_delta: SelectionDelta<RowKey>,
    selection_stamp: Option<UiValue>,
    pending_cursor: Option<(EditKey, SeatSelectionCursor<RowKey>)>,
    multiple: bool,
    activate_on_click: bool,
    swipe_toggle: bool,
    typeahead: Typeahead,
    rename: Option<Rename>,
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
            row_heights: FxHashMap::default(),
            variable_axis: OnceLock::new(),
            indentation: 0.0,
            drag_kind: None,
            focus_requests: VirtualFocus::default(),
            selection: SelectionCore::default(),
            selection_delta: SelectionDelta::default(),
            selection_stamp: None,
            pending_cursor: None,
            multiple: false,
            activate_on_click: false,
            swipe_toggle: false,
            typeahead: Typeahead::default(),
            rename: None,
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.multiple = prop("selection-mode").as_str() == Some("multiple");
        let mode = if self.multiple {
            SelectionMode::Multiple
        } else {
            SelectionMode::Single
        };
        if self.selection.mode() != mode {
            self.selection = SelectionCore::new(mode);
            self.selection_stamp = None;
            self.pending_cursor = None;
        }
        self.activate_on_click = prop("activate-on-click") == UiValue::Bool(true);
        self.swipe_toggle = prop("swipe-toggle") == UiValue::Bool(true);
        let height = row_height(Some(&prop("row-height")));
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
            if self.row_height != height {
                self.variable_axis.take();
            }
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
            UiValue::List(keys) if self.multiple => keys.iter().all(|key| {
                RowKey::from_value(key).is_some_and(|key| self.model.indices.contains_key(&key))
            }),
            value => {
                !self.multiple
                    && RowKey::from_value(value)
                        .is_some_and(|key| self.model.indices.contains_key(&key))
            }
        }
    }

    fn topology<'a>(&'a self, tree: &'a UiTree) -> TreeTopology<'a> {
        TreeTopology {
            model: &self.model,
            mounted: self.rows.as_ref().map(|rows| (tree, rows)),
        }
    }

    fn sync_selection(&mut self, accepted: &UiValue) {
        if self
            .selection_stamp
            .as_ref()
            .is_none_or(|old| !same_selection(old, accepted))
        {
            sync_selection_readback(
                &mut self.selection,
                &mut self.selection_delta,
                row_keys(accepted),
            );
            self.selection_stamp = Some(accepted.clone());
        }
    }

    pub(super) fn selection_accepted(&mut self, key: EditKey) {
        if let Some((_, cursor)) = self.pending_cursor.take_if(|(pending, _)| *pending == key) {
            self.selection.set_cursor(key.seat, cursor);
        }
    }

    fn select_value(
        &mut self,
        tree: &UiTree,
        accepted: &UiValue,
        key: &RowKey,
        seat: SeatId,
        (modifiers, fallback_anchor): (fret_core::Modifiers, Option<RowKey>),
    ) -> Option<(UiValue, SeatSelectionCursor<RowKey>)> {
        let mut selection = std::mem::take(&mut self.selection);
        let mut delta = std::mem::take(&mut self.selection_delta);
        let topology = self.topology(tree);
        let previous = selection.cursor(seat).cloned().unwrap_or_default();
        let proposal = topology.eligibility(key).is_selectable().then(|| {
            if modifiers.shift && self.multiple {
                prepare_range_cursor(&mut selection, seat, &topology, fallback_anchor);
            }
            selection.select_with_modifiers(seat, key, modifiers, &topology, &mut delta);
            let cursor = selection.cursor(seat).cloned().unwrap_or_default();
            let value = if self.multiple {
                ordered_selection(&selection, |key| Some(self.model.get(key)?.preorder))
            } else {
                key.to_value()
            };
            (value, cursor)
        });
        selection.set_cursor(seat, previous);
        self.selection = selection;
        self.selection_delta = delta;
        self.selection_stamp = None;
        self.sync_selection(accepted);
        proposal
    }

    pub fn visible_keys(&self) -> impl ExactSizeIterator<Item = &TextRowKey> + '_ {
        self.model
            .visible
            .iter()
            .map(|&index| &self.model.entries[index].row.key)
    }

    pub fn visible_typed_keys(&self) -> impl ExactSizeIterator<Item = &RowKey> + '_ {
        self.model
            .visible
            .iter()
            .map(|&index| &self.model.entries[index].key)
    }

    /// Reads the logical row, including rows hidden by a collapsed branch or a filter.
    pub fn row(&self, key: &str) -> Option<&TreeRow> {
        Some(&self.model.get_address(key)?.row)
    }

    pub fn row_info(&self, key: &str) -> Option<TreeRowInfo<'_>> {
        self.row_info_by_key(&self.model.get_address(key)?.key)
    }

    pub fn row_info_by_key(&self, key: &RowKey) -> Option<TreeRowInfo<'_>> {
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
        let mut entry = self.model.get_address(key)?;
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

    pub fn row_mount(&self, key: &TextRowKey) -> Option<&MountedBlueprint> {
        self.rows
            .as_ref()?
            .pool
            .row_mount(&self.model.get_address(key)?.key)
    }

    /// Iterates resident template mounts, including parked slots with no key.
    pub fn row_slots(&self) -> impl Iterator<Item = (Option<&TextRowKey>, &MountedBlueprint)> + '_ {
        self.rows.iter().flat_map(|rows| {
            rows.pool.slots().map(|(key, mount)| {
                (
                    key.and_then(|key| self.model.get(key))
                        .map(|entry| &entry.row.key),
                    mount,
                )
            })
        })
    }

    /// Returns the logical key of a reveal request waiting for its row to bind.
    pub fn pending_focus_key(&self, seat: SeatId) -> Option<&TextRowKey> {
        Some(&self.model.get(self.pending_focus_row_key(seat)?)?.row.key)
    }

    /// Returns the typed logical key awaiting realization for this seat.
    pub fn pending_focus_row_key(&self, seat: SeatId) -> Option<&RowKey> {
        Some(&self.focus_request(seat)?.key)
    }

    fn focus_request(&self, seat: SeatId) -> Option<&VirtualFocusRequest<RowKey>> {
        self.focus_requests.get(seat)
    }

    fn cancel_focus_request(&mut self, seat: SeatId) {
        self.focus_requests.cancel(seat);
    }

    pub fn row_node(&self, key: &str) -> Option<NodeId> {
        self.row_node_by_key(&self.model.get_address(key)?.key)
    }

    pub fn row_node_by_key(&self, key: &RowKey) -> Option<NodeId> {
        Some(self.rows.as_ref()?.live.get(key)?.item)
    }

    /// Returns each mounted row's key and semantic `item` node, in unspecified order.
    pub fn mounted_rows(&self) -> impl Iterator<Item = (&TextRowKey, NodeId)> + '_ {
        self.rows.iter().flat_map(|rows| {
            rows.live
                .iter()
                .filter_map(|(key, parts)| Some((&self.model.get(key)?.row.key, parts.item)))
        })
    }

    /// Returns the encoded address accepted by the string-addressed row APIs.
    pub fn row_key(&self, part: NodeId) -> Option<&TextRowKey> {
        Some(&self.model.get(self.row_typed_key(part)?)?.row.key)
    }

    pub fn row_typed_key(&self, part: NodeId) -> Option<&RowKey> {
        self.rows.as_ref()?.by_node.get(&part)
    }

    pub fn slot_token(&self, key: &TextRowKey) -> Option<SlotToken> {
        self.slot_token_by_key(&self.model.get_address(key)?.key)
    }

    fn slot_token_by_key(&self, key: &RowKey) -> Option<SlotToken> {
        self.rows.as_ref()?.pool.slot_token(key)
    }

    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        self.rows
            .as_ref()
            .is_some_and(|rows| rows.pool.accepts_slot_token(token))
    }

    fn toggle_target(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        key: &RowKey,
    ) -> Option<NodeId> {
        self.model.focus_index(key)?;
        let toggle = self.rows.as_ref()?.bound_parts(tree, key)?.toggle?;
        (tree.can_interact_for_seat(surface, seat, toggle, Interaction::Edit)
            && !tree.semantic_flags(toggle).contains(SemanticsFlags::SECRET))
        .then_some(toggle)
    }

    fn visit_swipe_rows(
        &mut self,
        input: &RoutedInput<'_>,
    ) -> Option<SmallVec<[(f32, RowKey, NodeId); 4]>> {
        let swipe = self.rows.as_mut()?.swipe.as_mut()?;
        let arena = input.tree.gesture_arena();
        let point = arena.sequence(swipe.gesture)?.last;
        let from = std::mem::replace(&mut swipe.last, point);
        let [_, vertical] = arena.last_sample(swipe.gesture)?.local_delta()?;
        if !input.physical_pointer || from == point || vertical == 0.0 {
            return None;
        }
        let parent = self.model.get(swipe.visited.first()?)?.parent;
        let rows = self.rows.as_ref()?;
        let swipe = rows.swipe.as_ref()?;
        let viewport = input.tree.visual_bounds(rows.host.viewport)?;
        let mut crossed = SmallVec::<[_; 4]>::new();
        for (key, parts) in &rows.live {
            if swipe.visited.contains(key)
                || self
                    .model
                    .get(key)
                    .is_none_or(|entry| entry.parent != parent)
            {
                continue;
            }
            if let Some(bounds) = input
                .tree
                .visual_bounds(parts.item)
                .and_then(|bounds| bounds.intersection(viewport))
                && let Some((entry, sample)) = pointer_segment_crossing(bounds, from, point)
                && let Some(hit) = input
                    .tree
                    .hit_test_with(input.surface, sample, input.hit_filter)
                && within(input.tree, hit, parts.item)
                && let Some(target) =
                    self.toggle_target(input.tree, input.surface, input.event.seat(), key)
            {
                crossed.push((entry, key.clone(), target));
            }
        }
        crossed.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let swipe = self.rows.as_mut()?.swipe.as_mut()?;
        swipe
            .visited
            .extend(crossed.iter().map(|(_, key, _)| key.clone()));
        Some(crossed)
    }

    pub fn row_path(&self, key: &TextRowKey, field: &str) -> Option<PathId> {
        self.row_path_by_key(&self.model.get_address(key)?.key, field)
    }

    pub fn row_path_by_key(&self, key: &RowKey, field: &str) -> Option<PathId> {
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

    fn axis(&self) -> Result<TreeAxis, TreeViewError> {
        if self.row_heights.is_empty() {
            return self.axis_for(&self.model).map(TreeAxis::Uniform);
        }
        self.variable_axis
            .get_or_init(|| self.axis_for(&self.model).ok().map(Arc::new))
            .clone()
            .map(TreeAxis::Measured)
            .ok_or(TreeViewError::InvalidGeometry)
    }

    fn axis_for(&self, model: &Model) -> Result<VirtualAxis, TreeViewError> {
        self.axis_for_height(model, self.row_height)
    }

    fn axis_for_height(
        &self,
        model: &Model,
        row_height: f32,
    ) -> Result<VirtualAxis, TreeViewError> {
        let sizes = if self.row_heights.is_empty() {
            SizeModel::Uniform(f64::from(row_height))
        } else {
            let sizes = model.visible.iter().map(|&index| {
                let key = &model.entries[index].key;
                f64::from(self.row_heights.get(key).copied().unwrap_or(row_height))
            });
            SizeModel::Variable(
                SegmentTree::new(sizes.collect()).ok_or(TreeViewError::InvalidGeometry)?,
            )
        };
        VirtualAxis::new(model.visible.len(), 1, sizes)
            .filter(|axis| axis.total_size() <= f64::from(f32::MAX))
            .ok_or(TreeViewError::InvalidGeometry)
    }

    fn invalidate_rows(&mut self) {
        if let Some(rows) = &mut self.rows {
            rows.model_revision = rows.model_revision.wrapping_add(1);
            rows.dirty = true;
        }
    }

    fn model_position(&self, tree: &UiTree) -> (Vec<RowKey>, Option<ReadingAnchor<RowKey>>) {
        let order: Vec<_> = self.visible_typed_keys().cloned().collect();
        let reading = self.rows.as_ref().and_then(|rows| {
            let axis = self.axis().ok()?;
            let (native, extent, _) = rows.viewport(tree, self.row_height);
            let offset = rows.pending_scroll.unwrap_or(native);
            let limit = axis.scroll_limit(extent);
            let band = axis.lookup(offset.clamp(0.0, limit));
            Some(ReadingAnchor::capture(
                &axis,
                offset,
                extent,
                if limit > 0.0 {
                    ScrollAnchor::End
                } else {
                    ScrollAnchor::Start
                },
                band,
                self.model.key(band)?.clone(),
            ))
        });
        (order, reading)
    }

    fn check_model_position(
        &self,
        tree: &UiTree,
        model: &Model,
        order: &[RowKey],
        reading: Option<&ReadingAnchor<RowKey>>,
    ) -> Result<Option<f64>, TreeViewError> {
        let axis = self.axis_for(model)?;
        let Some(rows) = &self.rows else {
            return Ok(None);
        };
        let (_, extent, origin) = rows.viewport(tree, self.row_height);
        let scroll = reading.map(|reading| {
            let index = model
                .get(&reading.key)
                .and_then(|entry| entry.visible)
                .map(|visible| visible.index)
                .or_else(|| model.nearest_index(order, reading.index, false));
            reading.restore(&axis, extent, index)
        });
        if rows.skin.capacity.is_some() {
            rows.plan(
                tree,
                model,
                &axis,
                self.row_height,
                self.rename.as_ref(),
                scroll,
            )?;
            if let Some(scroll) = scroll {
                let requested = (scroll + origin).max(0.0) as f32;
                let limit = tree.scroll_limit(rows.host.viewport)[1];
                if requested > limit {
                    rows.plan(
                        tree,
                        model,
                        &axis,
                        self.row_height,
                        self.rename.as_ref(),
                        Some(f64::from(limit) - origin),
                    )?;
                }
            }
        }
        Ok(scroll)
    }

    fn apply_model_position(&mut self, tree: &UiTree, order: &[RowKey], scroll: Option<f64>) {
        self.variable_axis.take();
        let model = &self.model;
        let topology = TreeTopology {
            model,
            mounted: self.rows.as_ref().map(|rows| (tree, rows)),
        };
        if self.multiple {
            repair_selection_endpoints(
                &mut self.selection,
                &mut self.pending_cursor,
                &mut self.selection_delta,
                &KeyOrder::new(order),
                &topology,
            );
            self.selection_stamp = None;
        }
        self.focus_requests.retain_cursors(|key| {
            let next = model
                .visible_ancestor(key)
                .map(|entry| &entry.key)
                .or_else(|| {
                    let index = order.iter().position(|old| old == key)?;
                    model
                        .nearest_index(order, index, true)
                        .and_then(|index| model.key(index))
                        .or_else(|| {
                            topology
                                .presentation_order()
                                .find(|key| topology.focusable(key))
                        })
                });
            if let Some(next) = next {
                key.clone_from(next);
                true
            } else {
                false
            }
        });
        self.focus_requests
            .retain(|request| model.focus_index(&request.key).is_some());
        if let Some(rows) = &mut self.rows {
            rows.pending_scroll = scroll;
        }
        self.invalidate_rows();
    }

    fn set_expanded(
        &mut self,
        tree: &UiTree,
        indices: &[usize],
        expanded: bool,
    ) -> Result<Vec<RowKey>, TreeViewError> {
        if !self.model.query.is_empty() {
            return Ok(Vec::new());
        }
        let changed: Vec<_> = indices
            .iter()
            .copied()
            .filter(|&index| {
                let entry = &self.model.entries[index];
                !entry.row.disabled && !entry.children.is_empty() && entry.row.expanded != expanded
            })
            .collect();
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let (order, reading) = self.model_position(tree);
        for &index in &changed {
            self.model.entries[index].row.expanded = expanded;
        }
        self.model.rebuild();
        match self.check_model_position(tree, &self.model, &order, reading.as_ref()) {
            Ok(scroll) => {
                self.apply_model_position(tree, &order, scroll);
                Ok(changed
                    .into_iter()
                    .map(|index| self.model.entries[index].key.clone())
                    .collect())
            }
            Err(error) => {
                for index in changed {
                    self.model.entries[index].row.expanded = !expanded;
                }
                self.model.rebuild();
                Err(error)
            }
        }
    }

    fn active_entry(&self, value: &UiValue, seat: SeatId) -> Option<&Entry> {
        self.focus_requests
            .cursor(seat)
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
        row_keys(value)
            .find_map(|key| self.model.visible_ancestor(&key))
            .or_else(|| {
                self.model
                    .visible
                    .iter()
                    .map(|&index| &self.model.entries[index])
                    .find(|entry| !entry.row.disabled)
            })
    }

    fn rename_binding_is_live(&self, tree: &UiTree, rename: &Rename) -> bool {
        self.slot_token_by_key(&rename.key) == Some(rename.token)
            && self
                .rows
                .as_ref()
                .and_then(|rows| rows.bound_parts(tree, &rename.key))
                .and_then(|parts| parts.input)
                == Some(rename.editor)
            && self
                .rows
                .as_ref()
                .and_then(|rows| rows.pool.row_mount(&rename.key))
                .is_some_and(|mount| within(tree, rename.editor, mount.root()))
    }

    fn rename_is_eligible(&self, tree: &UiTree, root: NodeId, rename: &Rename) -> bool {
        self.model.focus_index(&rename.key).is_some()
            && rename.presenting == presenting_root(tree, root)
            && tree.focus_surface(rename.seat) == Some(rename.surface)
            && tree.window_has_focus(rename.surface)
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
            .map(|entry| &entry.key);
        let editing = self.rename.as_ref().map(|rename| &rename.key);
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        root.semantics.multiselectable = self.multiple;
        root.semantics.active_descendant = active.and_then(|key| self.row_node_by_key(key));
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
            self.focus_requests
                .cursors()
                .filter_map(|(seat, key)| Some((seat, cursor(self.model.visible_ancestor(key)?)?))),
        );
        for (key, parts) in &rows.live {
            let Some(info) = self.row_info_by_key(key) else {
                continue;
            };
            let entry = &self.model.entries[self.model.visible[info.index]];
            let branch = !entry.children.is_empty();
            let eligible = self.topology(tree).focusable(key);
            let expandable = branch && self.model.query.is_empty() && eligible;
            let mut pseudo = PseudoState::empty();
            pseudo.set(PseudoState::SELECTED, self.selection.contains(key));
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
            if let Some(hover) = rows
                .drags
                .iter()
                .filter_map(|drag| drag.hover)
                .find(|hover| hover.node == parts.item)
            {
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
            row.semantics
                .actions
                .set(SemanticsActions::ACTIVATE, control.writable() && eligible);
            row.semantics
                .actions
                .set(SemanticsActions::EXPAND, expandable && !info.expanded);
            row.semantics
                .actions
                .set(SemanticsActions::COLLAPSE, expandable && info.expanded);
            let spec = if branch { control.spec } else { &TREE_LEAF };
            projector.project(tree, spec, parts.item, Some(ITEM), row);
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
            if let Some(toggle) = parts.toggle {
                let mut projection = Projection::default();
                let surface = rows.host.surface;
                projection.semantics.actions.set(
                    SemanticsActions::ACTIVATE,
                    control.actions.contains_key(&("toggle", control.root))
                        && self
                            .toggle_target(tree, surface, SeatId::PRIMARY, key)
                            .is_some(),
                );
                projector.project(tree, control.spec, toggle, Some(TOGGLE), projection);
            }
        }
    }
}

impl Rows {
    fn new_pool(host_surface: NodeId, skin: &TreeViewSkin) -> VirtualRowPool<RowKey> {
        VirtualRowPool::new(
            Arc::clone(&skin.module),
            skin.template.clone(),
            skin.capacity.unwrap_or(usize::MAX),
            ROW_FIELDS,
        )
        .with_presenting_surface(host_surface)
    }

    fn mount(tree: &mut UiTree, host: RowHost, skin: TreeViewSkin) -> Result<Self, TreeViewError> {
        if skin.capacity == Some(0) {
            return Err(VirtualRowPoolError::Capacity(0).into());
        }
        let pool = Self::new_pool(host.surface, &skin);
        Self::attach_pool(tree, host, skin, pool)
    }

    fn attach_pool(
        tree: &mut UiTree,
        host: RowHost,
        skin: TreeViewSkin,
        pool: VirtualRowPool<RowKey>,
    ) -> Result<Self, TreeViewError> {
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
            pool,
            host,
            canvas,
            drag_kind: skin.drag_kind,
            skin,
            slots: FxHashMap::default(),
            live: FxHashMap::default(),
            by_node: FxHashMap::default(),
            draggable: FxHashMap::default(),
            drags: Vec::new(),
            swipe: None,
            window: Vec::new(),
            last_viewport: None,
            failed_window: None,
            model_revision: 0,
            dirty: true,
            pending_scroll: None,
            binding_layout: FxHashMap::default(),
            string_row_key: false,
            sticky: None,
        })
    }

    fn viewport(&self, tree: &UiTree, row_height: f32) -> (f64, f64, f64) {
        self.host.measure(tree, Some(self.canvas), row_height)
    }

    fn reveal_offset(
        &self,
        tree: &UiTree,
        model: &Model,
        axis: &VirtualAxis,
        row_height: f32,
        index: usize,
    ) -> Option<(f64, f64)> {
        let (native, extent, origin) = self.viewport(tree, row_height);
        let current = self.pending_scroll.unwrap_or(native);
        let inset = Self::sticky_at(model, axis, current)
            .filter(|(_, sticky, _)| sticky.index != index)
            .map_or(0.0, |(_, _, inset)| inset);
        let offset = axis.scroll_to_index_with_insets(
            index,
            ScrollAlign::Nearest,
            current,
            extent,
            [inset, 0.0],
        )?;
        Some((offset, origin))
    }

    fn sticky_at<'a>(
        model: &'a Model,
        axis: &VirtualAxis,
        offset: f64,
    ) -> Option<(&'a Entry, Visible, f64)> {
        let &index = model.visible.get(axis.lookup(offset))?;
        let parent = &model.entries[model.entries[index].parent?];
        let visible = parent.visible?;
        let start = axis.prefix(visible.index);
        let height = axis.prefix(visible.index + 1) - start;
        (start < offset).then(|| {
            (
                parent,
                visible,
                height.min((axis.prefix(visible.end) - offset).max(0.0)),
            )
        })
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
        let token = self.pool.slot_token(key)?;
        self.pool.accepts_slot_token_in(tree, token).then_some(())?;
        let root = self.pool.row_mount(key)?.root();
        let parts = *self.live.get(key)?;
        (tree.parent(root) == Some(self.canvas)
            && tree.kind(parts.item).is_some()
            && within(tree, parts.item, root))
        .then_some(parts)
    }

    fn retire_swipe(&mut self, tree: &mut UiTree) {
        if let Some(swipe) = self.swipe.take()
            && swipe.has_capture(tree)
        {
            let (device, pointer) = swipe.contact;
            let _ = tree.release_pointer_capture_for_device(device, pointer, swipe.source.node);
        }
    }

    fn focus_outcome(
        &self,
        tree: &UiTree,
        request: &VirtualFocusRequest<RowKey>,
    ) -> VirtualFocusOutcome<NodeId> {
        if self.host.surface != request.surface || !request.is_current(tree, request.owner()) {
            return VirtualFocusOutcome::Rejected;
        }
        let Some(&(token, revision)) = self.binding_layout.get(&request.key) else {
            return VirtualFocusOutcome::Pending;
        };
        let Some(parts) = self
            .bound_parts(tree, &request.key)
            .filter(|_| self.pool.slot_token(&request.key) == Some(token))
        else {
            return VirtualFocusOutcome::Rejected;
        };
        if tree.settled_layout_revision() == revision {
            return VirtualFocusOutcome::Pending;
        }
        let Some(occupant) = tree
            .occupant_id(parts.item)
            .filter(|_| tree.bounds(parts.item).is_some())
        else {
            return VirtualFocusOutcome::Rejected;
        };
        request.resolve_candidate(tree, Some(occupant))
    }

    fn pinned_indices(
        &self,
        tree: &UiTree,
        model: &Model,
        rename: Option<&Rename>,
    ) -> SmallVec<[usize; 2]> {
        let mut pinned = SmallVec::new();
        pinned.extend(rename.and_then(|rename| model.focus_index(&rename.key)));
        pinned.extend(self.live.iter().filter_map(|(key, parts)| {
            tree.drag_source_active(parts.item)
                .then(|| model.focus_index(key))
                .flatten()
        }));
        pinned.sort_unstable();
        pinned.dedup();
        pinned
    }

    fn plan(
        &self,
        tree: &UiTree,
        model: &Model,
        axis: &VirtualAxis,
        row_height: f32,
        rename: Option<&Rename>,
        scroll: Option<f64>,
    ) -> Result<VirtualPlan, TreeViewError> {
        let (native, extent, _) = self.viewport(tree, row_height);
        let pins = self.pinned_indices(tree, model, rename);
        plan_tree_window(axis, scroll.unwrap_or(native), extent, &self.skin, &pins)
            .map_err(Into::into)
    }

    fn probe_empty(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), TreeViewError> {
        let key = RowKey::default();
        let values = [key.to_value(), UiValue::from("")];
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

    fn position_row(
        tree: &mut UiTree,
        root: NodeId,
        parts: RowParts,
        axis: &VirtualAxis,
        index: usize,
        indentation: f32,
    ) -> Result<(), fret_core::TreeError> {
        if let Some(indent) = parts.indent {
            tree.node_mut(indent)?.edit_style(|style| {
                style.width = Length::Px(indentation);
                style.flex_shrink = 0.0;
            })?;
        }
        tree.node_mut(root)?.edit_style(|style| {
            style.position = Position::Absolute;
            style.inset.top = Length::Px(axis.prefix(index) as f32);
            style.inset.start = Length::Px(if parts.indent.is_some() {
                0.0
            } else {
                indentation
            });
            style.inset.end = Length::Px(0.0);
            style.width = Length::Auto;
            style.height = Length::Px((axis.prefix(index + 1) - axis.prefix(index)) as f32);
            style.overflow_anchor = OverflowAnchor::None;
            style.pointer_filter = PointerFilter::IgnoreSelf;
        })
    }

    fn bind_window(
        &mut self,
        tree: &mut UiTree,
        model: &Model,
        axis: &VirtualAxis,
        indentation: f32,
        window: Vec<usize>,
    ) -> Result<(), TreeViewError> {
        self.live.clear();
        self.by_node.clear();
        self.binding_layout
            .retain(|key, (token, _)| self.pool.slot_token(key) == Some(*token));
        for &index in &window {
            let entry = &model.entries[model.visible[index]];
            let key = &entry.key;
            let mount = self
                .pool
                .row_mount(key)
                .ok_or(VirtualRowPoolError::Detached)?;
            let root = mount.root();
            if let Some(token) = self.pool.slot_token(key) {
                self.binding_layout
                    .entry(key.clone())
                    .or_insert((token, tree.settled_layout_revision()));
            }
            let parts = match self.slots.entry(root) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(RowParts::read(tree, mount)?)
                }
            };
            Self::position_row(
                tree,
                root,
                parts,
                axis,
                index,
                entry.depth as f32 * indentation,
            )?;
            self.by_node
                .extend(parts.nodes().map(|(_, node)| (node, key.clone())));
            self.live.insert(key.clone(), parts);
        }
        if self
            .swipe
            .as_ref()
            .is_some_and(|swipe| !swipe.is_current(tree, &self.pool))
        {
            self.retire_swipe(tree);
        }
        self.register_drag_rows(tree, model);
        self.window = window;
        self.dirty = false;
        Ok(())
    }

    fn install_owners(
        &self,
        tree: &mut UiTree,
        model: &Model,
        owners: &mut FxHashMap<NodeId, PartOwner>,
        root: NodeId,
        id: ControlId,
    ) {
        for (key, parts) in &self.live {
            if let Some(entry) = model.get(key)
                && let Some(visible) = entry.visible
            {
                tree.set_logical_focus_row(
                    parts.item,
                    root,
                    LogicalFocusRow {
                        key: entry.row.key.clone(),
                        index: visible.index,
                        parent: entry.row.parent.clone(),
                    },
                );
            }
            owners.extend(
                parts
                    .nodes()
                    .map(|(part, node)| (node, PartOwner { control: id, part })),
            );
        }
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
        let requested = self.plan(tree, model, axis, row_height, rename, self.pending_scroll)?;
        if self.dirty {
            let extent = Length::Px(axis.total_size() as f32);
            tree.node_mut(self.canvas)?
                .edit_style(|style| style.height = extent)?;
        }
        let plan = if self.pending_scroll.is_some() || native > axis.scroll_limit(extent) {
            if self.scroll_to(tree, requested.scroll_offset, origin) {
                self.pending_scroll = None;
                requested
            } else {
                self.pending_scroll = Some(requested.scroll_offset);
                self.plan(tree, model, axis, row_height, rename, None)?
            }
        } else {
            requested
        };
        let mut window: Vec<_> = plan.indices().collect();
        window.sort_unstable();
        if self.dirty || self.window != window {
            let mut values: Vec<_> = window
                .iter()
                .map(|&index| {
                    let entry = &model.entries[model.visible[index]];
                    (
                        entry.key.clone(),
                        [
                            if self.string_row_key {
                                UiValue::from(entry.row.key.as_str())
                            } else {
                                entry.key.to_value()
                            },
                            UiValue::from(entry.row.label.as_str()),
                        ],
                    )
                })
                .collect();
            let result = self.pool.reconcile_authoritative(
                tree,
                store,
                self.canvas,
                values
                    .iter()
                    .map(|(key, values)| (key.clone(), values.as_slice())),
            );
            if matches!(&result, Err(VirtualRowPoolError::InvalidValue(name)) if name == "row_key")
                && !self.string_row_key
                && values.iter().any(|(key, _)| key.as_str().is_none())
            {
                for (key, values) in &mut values {
                    values[0] = UiValue::from(key.focus_key());
                }
                self.pool.reconcile_authoritative(
                    tree,
                    store,
                    self.canvas,
                    values
                        .iter()
                        .map(|(key, values)| (key.clone(), values.as_slice())),
                )?;
                self.string_row_key = true;
            } else {
                result?;
            }
            self.bind_window(tree, model, axis, indentation, window)?;
        }
        self.sticky = (!plan.visible.is_empty())
            .then(|| Self::sticky_at(model, axis, plan.scroll_offset))
            .flatten()
            .map(|(parent, visible, inset)| StickyParent {
                key: parent.row.key.clone(),
                label: parent.row.label.clone(),
                depth: parent.depth,
                offset: inset - (axis.prefix(visible.index + 1) - axis.prefix(visible.index)),
            });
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
                    payload.text = key.as_str().map(Into::into);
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
        let mut target = DropTarget::new(kind);
        target.zones = DropZones::VerticalInset;
        let mut targets = FxHashSet::default();
        for drag in &self.drags {
            let validation = self.drop_validation(tree, model, drag);
            if let Some(validation) = &validation {
                targets.extend(validation.targets.keys().copied());
            }
            *drag
                .validation
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = validation;
        }
        for parts in self.live.values() {
            tree.set_drop_target(
                parts.item,
                targets.contains(&parts.item).then(|| target.clone()),
            );
        }
    }

    fn drop_validation(
        &self,
        tree: &UiTree,
        model: &Model,
        drag: &RowDrag,
    ) -> Option<RowDropValidation> {
        let row = |key| {
            Some(DropRow {
                slot: self.pool.slot_token(key)?.occupant(),
                item: tree.occupant_id(self.bound_parts(tree, key)?.item)?,
            })
        };
        let mut members = SmallVec::new();
        for key in &drag.keys {
            model.focus_index(key)?;
            if self.live.contains_key(key) {
                members.push(row(key)?);
            }
        }
        let targets = self
            .live
            .keys()
            .filter_map(|key| {
                model.focus_index(key)?;
                let row = row(key)?;
                let allowed = |zone| drag.keys.iter().all(|from| model.can_drop(from, key, zone));
                let (inside, sibling) = (allowed(DropZone::Inside), allowed(DropZone::Before));
                (inside || sibling).then_some((row.item.node, (row, inside, sibling)))
            })
            .collect();
        Some(RowDropValidation {
            source: drag.source,
            canvas: self.canvas,
            members,
            targets,
        })
    }

    fn drag_for_payload(
        &self,
        tree: &UiTree,
        node: NodeId,
        payload: &DragPayload,
    ) -> Option<&RowDrag> {
        let source = tree.occupant_id(node)?;
        self.drags.iter().find(|drag| {
            drag.source == source
                && payload.transfer_identity().is_none_or(|transfer| {
                    (transfer.key.device, transfer.key.pointer) == drag.contact
                        && drag.transfer.is_none_or(|key| key == transfer.key)
                })
                && drag.payload.kind == payload.kind
                && drag.payload.text == payload.text
                && drag.payload.handles == payload.handles
        })
    }

    fn hover_is_current(&self, tree: &UiTree, drag: &RowDrag, hover: DropHover) -> bool {
        tree.active_transfer_drags().any(|transfer| {
            Some(transfer.key) == drag.transfer && transfer.over == Some((hover.node, hover.zone))
        }) && self.by_node.get(&hover.node).is_some_and(|key| {
            self.pool.slot_token(key) == Some(hover.target)
                && drag.allows(tree, hover.node, hover.zone)
        })
    }

    fn drop_hover(&self, tree: &UiTree, drag: &RowDrag) -> Option<DropHover> {
        let (node, zone) = tree
            .active_transfer_drags()
            .find(|transfer| Some(transfer.key) == drag.transfer)?
            .over?;
        let key = self.by_node.get(&node)?;
        let target = self.pool.slot_token(key)?;
        drag.allows(tree, node, zone)
            .then_some(DropHover { target, node, zone })
    }

    fn attach_drop_validator(tree: &mut UiTree, drag: &mut RowDrag) {
        if drag.transfer.is_some() {
            return;
        }
        let key = tree
            .active_transfer_drags()
            .find(|transfer| {
                let handoff = transfer.session.handoff();
                transfer.surface == drag.surface
                    && (handoff.device, handoff.pointer) == drag.contact
                    && handoff.source == drag.source
            })
            .map(|transfer| transfer.key);
        if let Some(key) = key {
            let validation = Arc::clone(&drag.validation);
            let validator: Arc<TransferDropValidator> =
                Arc::new(move |tree, source, target, _, zone| {
                    validate_row_drop(&validation, tree, source, target, zone)
                });
            if tree.set_transfer_drop_validator(key, Some(validator)) {
                drag.transfer = Some(key);
            }
        }
    }

    fn update_drags(
        &mut self,
        tree: &mut UiTree,
        model: &Model,
        sample: Option<TreeDragSample<'_>>,
    ) -> bool {
        let count = self.drags.len();
        let mut changed = false;
        for index in (0..count).rev() {
            let drag = &mut self.drags[index];
            Self::attach_drop_validator(tree, drag);
            let sample = sample.filter(|sample| sample.matches(drag));
            if !drag.is_current(tree, &self.pool)
                || sample.is_some_and(|sample| {
                    matches!(
                        sample.event,
                        InputEvent::PointerUp {
                            button: PointerButton::Primary,
                            ..
                        } | InputEvent::PointerCancel { .. }
                    )
                })
            {
                let drag = self.drags.remove(index);
                changed |= drag.hover.is_some();
                let source = drag.source.node;
                if drag.payload.handles.len() > 1
                    && self.draggable.get(&source) == Some(&drag.token)
                    && !tree.drag_source_active(source)
                    && !self.drags.iter().any(|other| other.source == drag.source)
                {
                    let mut payload =
                        DragPayload::new(drag.payload.kind, tree.semantics_id(source));
                    payload.text = drag.payload.text;
                    tree.set_drag_source(source, Some(payload));
                }
                continue;
            }
            let candidate = self.drop_hover(tree, &self.drags[index]);
            let drag = &mut self.drags[index];
            if drag.hover != candidate {
                drag.hover = candidate;
                drag.dwell = Duration::ZERO;
                changed = true;
            }
        }
        if count != self.drags.len() {
            self.register_drop_targets(tree, model);
        }
        changed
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
        self.install_tree_view_skin(tree, store, Some(mount), id, host, skin.clone())?;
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
        mount: Option<&MountedBlueprint>,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) -> Result<(), TreeViewError> {
        if let Some(view) = self.tree_view_mut(id)
            && let Some(rows) = &mut view.rows
            && rows.host == host
            && tree.parent(rows.canvas) == Some(host.content)
            && rows.skin.shares_pool_layout(&skin)
        {
            match rows
                .pool
                .reload_module(tree, store, Arc::clone(&skin.module))
            {
                Ok(()) => {
                    rows.slots = rows
                        .pool
                        .slots()
                        .map(|(_, mount)| Ok((mount.root(), RowParts::read(tree, mount)?)))
                        .collect::<Result<_, TreeViewError>>()?;
                    if let Some(mount) = mount {
                        rows.pool.inherit_themes(tree, store, mount, host.content)?;
                    }
                    rows.skin = skin;
                    rows.dirty = true;
                    rows.failed_window = None;
                    view.pending_skin = None;
                    return Ok(());
                }
                Err(VirtualRowPoolError::IncompatibleTemplate) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let axis = view.axis()?;
        let mut rows = Rows::mount(tree, host, skin)?;
        rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
        let themed = mount.map_or(Ok(()), |mount| {
            rows.pool.inherit_themes(tree, store, mount, host.content)
        });
        let initialized = if let Err(error) = themed {
            Err(error.into())
        } else if view.model.visible.is_empty() {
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
        Ok(())
    }

    fn try_tree_view_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: Option<&MountedBlueprint>,
        id: ControlId,
        host: RowHost,
        skin: TreeViewSkin,
    ) {
        if self
            .install_tree_view_skin(tree, store, mount, id, host, skin.clone())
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
        self.replace_tree_view_rows(tree, store, id, rows)
    }

    /// Replaces the logical rows with typed keys. Pinning, selection and action
    /// payloads preserve their key types across template reassignments.
    pub fn set_tree_view_rows_by_key(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        rows: impl IntoIterator<Item = TreeRow<RowKey>>,
    ) -> Result<(), TreeViewError> {
        self.replace_tree_view_rows(tree, store, id, rows)
    }

    fn replace_tree_view_rows<Key: Into<RowKey>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        rows: impl IntoIterator<Item = TreeRow<Key>>,
    ) -> Result<(), TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let mut model = Model::new(rows)?;
        for entry in &mut model.entries {
            if let Some(previous) = view.model.get(&entry.key) {
                entry.name_revision = previous
                    .name_revision
                    .wrapping_add(u64::from(entry.row.label != previous.row.label));
            }
        }
        if !view.model.query.is_empty() {
            model.query = view.model.query.clone();
            model.rebuild();
        }
        let (order, reading) = view.model_position(tree);
        let scroll = view.check_model_position(tree, &model, &order, reading.as_ref())?;
        view.model = model;
        view.row_heights
            .retain(|key, _| view.model.get(key).is_some());
        view.apply_model_position(tree, &order, scroll);
        self.refresh_tree_view(tree, store, id)
    }

    /// Overrides the measured height of a logical row; `None` restores the skin default.
    pub fn set_tree_row_height(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        key: &str,
        height: Option<f32>,
    ) -> Result<bool, TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        if height.is_some_and(|height| !height.is_finite() || height <= 0.0) {
            return Err(TreeViewError::InvalidGeometry);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let Some(key) = view.model.get_address(key).map(|entry| entry.key.clone()) else {
            return Ok(false);
        };
        if view.row_heights.get(&key).copied() == height {
            return Ok(false);
        }
        let (order, reading) = view.model_position(tree);
        let previous = if let Some(height) = height {
            view.row_heights.insert(key.clone(), height)
        } else {
            view.row_heights.remove(&key)
        };
        match view.check_model_position(tree, &view.model, &order, reading.as_ref()) {
            Ok(scroll) => view.apply_model_position(tree, &order, scroll),
            Err(error) => {
                if let Some(previous) = previous {
                    view.row_heights.insert(key, previous);
                } else {
                    view.row_heights.remove(&key);
                }
                return Err(error);
            }
        }
        self.refresh_tree_view(tree, store, id)?;
        Ok(true)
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
            let (order, reading) = view.model_position(tree);
            let previous = std::mem::replace(&mut view.model.query, query.into());
            view.model.rebuild();
            match view.check_model_position(tree, &view.model, &order, reading.as_ref()) {
                Ok(scroll) => view.apply_model_position(tree, &order, scroll),
                Err(error) => {
                    view.model.query = previous;
                    view.model.rebuild();
                    return Err(error);
                }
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
        let Some(key) = RowKey::from_focus_key(key) else {
            return Ok(false);
        };
        self.set_tree_row_expanded_by_key(tree, store, id, &key, expanded)
    }

    fn set_tree_row_expanded_by_key(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        key: &RowKey,
        expanded: bool,
    ) -> Result<bool, TreeViewError> {
        if !self.owns(tree, store) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let Some(&index) = view.model.indices.get(key) else {
            return Ok(false);
        };
        let changed = !view.set_expanded(tree, &[index], expanded)?.is_empty();
        if changed {
            self.refresh_tree_view(tree, store, id)?;
        }
        Ok(changed)
    }

    /// Focuses the tree container and reveals a row addressed by [`TreeView::row_key`].
    /// The row becomes the active descendant after binding and layout if the seat still
    /// holds the focus revision captured for the reveal.
    pub fn focus_tree_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        RowKey::from_focus_key(key)
            .is_some_and(|key| self.focus_tree_item_by_key(tree, surface, id, &key, seat))
    }

    /// Focuses and reveals a row by its literal, typed key.
    pub fn focus_tree_item_by_key(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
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
        let topology = view.topology(tree);
        let (Some(index), Ok(axis), Some(rows)) = (
            topology
                .presentation_index(key)
                .filter(|_| topology.focusable(key)),
            view.axis(),
            &view.rows,
        ) else {
            return false;
        };
        if view.rename.is_some() {
            return false;
        }
        let first = view
            .focus_requests
            .first()
            .is_none_or(|pending| pending.seat == seat);
        let reveal = first
            .then(|| rows.reveal_offset(tree, &view.model, &axis, view.row_height, index))
            .flatten();
        if !view
            .focus_requests
            .request(tree, surface, control.root, seat, key.clone())
        {
            return false;
        }
        if let Some((offset, origin)) = reveal {
            rows.scroll_to(tree, offset, origin);
        }
        tree.request_anim_frame(surface);
        true
    }

    /// Invalidates a request when the host changes focus ownership outside the tree.
    pub fn note_tree_focus_ownership_changed(&mut self, id: ControlId, seat: SeatId) {
        if let Some(view) = self.tree_view_mut(id) {
            view.focus_requests.note_focus_ownership_changed(seat);
        }
    }

    /// Records a host presentation change that bypasses routed window focus events.
    pub fn note_tree_surface_presentation_changed(&mut self, surface: NodeId) {
        for id in self.tree_views.iter().copied() {
            if let Behavior::TreeView(view) = &mut self.controls[id].behavior {
                view.focus_requests
                    .note_surface_presentation_changed(surface);
            }
        }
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
        let Some(key) = RowKey::from_focus_key(&request.key) else {
            return;
        };
        let parent = request
            .previous_parent
            .as_deref()
            .and_then(RowKey::from_focus_key);
        let index = model.restore_index(&key, request.previous_index, parent.as_ref());
        if let Some(&index) = index.and_then(|index| model.visible.get(index)) {
            let key = model.entries[index].key.clone();
            self.focus_tree_item_by_key(tree, request.surface, id, &key, request.seat);
        }
    }

    /// Enters the F2 inline editor for a row addressed by [`TreeView::row_key`].
    pub fn rename_tree_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        RowKey::from_focus_key(key)
            .is_some_and(|key| self.rename_tree_row_by_key(tree, store, surface, id, &key, seat))
    }

    /// Enters the F2 inline editor for a row by its literal, typed key.
    pub fn rename_tree_row_by_key(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
        seat: SeatId,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        if !self.owns(tree, store)
            || seat != SeatId::PRIMARY
            || control.secret
            || !control.actions.contains_key(&("rename", control.root))
            || !self.focus_tree_item_by_key(tree, surface, id, key, seat)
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
            self.try_tree_view_skin(tree, store, None, id, pending.host, pending.skin.clone());
        }
        let view = self.tree_view(id).ok_or(TreeViewError::Unavailable)?;
        let root = self.controls[id].root;
        if let Some(rename) = &view.rename {
            if !view.rename_is_eligible(tree, root, rename) {
                self.cancel_tree_rename(tree, id, true);
            } else if tree.focused_for_seat(rename.seat) != Some(rename.editor)
                && tree.marked_range_utf16(rename.editor).is_none()
            {
                self.commit_tree_rename(tree, store, id, false);
            }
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
        let focus = view.focus_requests.first();
        let reveal = focus.and_then(|request| view.model.focus_index(&request.key));
        let axis = view.axis()?;
        let mut range_edits = SmallVec::<[_; 2]>::new();
        if let Some(rows) = &mut view.rows {
            let previous_scroll = rows.pending_scroll;
            if let Some(index) = reveal {
                rows.pending_scroll = rows
                    .reveal_offset(tree, &view.model, &axis, view.row_height, index)
                    .map(|(offset, _)| offset)
                    .or(previous_scroll);
            }
            let previous: SmallVec<[_; 32]> = rows.by_node.keys().copied().collect();
            let drag_kind = view.drag_kind.or(rows.skin.drag_kind);
            if rows.drag_kind != drag_kind {
                for node in rows.draggable.drain().map(|(node, _)| node) {
                    tree.set_drag_source(node, None);
                    tree.set_drop_target(node, None);
                }
                rows.drags.clear();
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
                rows.register_drop_targets(tree, &view.model);
                if let TreeViewError::Pool(VirtualRowPoolError::Capacity(capacity)) = &error {
                    rows.failed_window = Some(FailedWindow {
                        viewport: rows.viewport(tree, view.row_height),
                        capacity: *capacity,
                        model_revision: rows.model_revision,
                        pinned: rows.pinned_indices(tree, &view.model, view.rename.as_ref()),
                        focus_sequence: focus.map(|request| request.sequence),
                    });
                    if self.update_tree_hover(tree, id, None) {
                        self.project(tree, id);
                    }
                } else {
                    rows.failed_window = None;
                }
                return Err(error);
            }
            rows.failed_window = None;
            for node in previous
                .into_iter()
                .filter(|node| !rows.by_node.contains_key(node))
            {
                tree.clear_logical_focus_item(node);
                self.owners.remove(&node);
            }
            rows.install_owners(tree, &view.model, &mut self.owners, root, id);
            let (offset, extent, _) = rows.viewport(tree, view.row_height);
            let sticky = Rows::sticky_at(&view.model, &axis, offset);
            let mut terminal = SmallVec::<[_; 2]>::new();
            for request in view.focus_requests.iter() {
                let outcome = rows.focus_outcome(tree, request);
                let ready = matches!(outcome, VirtualFocusOutcome::Ready(_))
                    && view.model.focus_index(&request.key).is_some_and(|index| {
                        let leading = sticky
                            .filter(|(_, parent, _)| parent.index != index)
                            .map_or(0.0, |(_, _, inset)| inset);
                        axis.prefix(index) < offset + extent
                            && axis.prefix(index + 1) > offset + leading
                    });
                if ready || matches!(outcome, VirtualFocusOutcome::Rejected) {
                    terminal.push((request.seat, ready));
                }
            }
            for (seat, ready) in terminal {
                let request = view.focus_requests.take(seat).expect("resolved tree focus");
                if ready {
                    if let Some(range) = request.range {
                        range_edits.push((request.surface, seat, request.key.clone(), range));
                    }
                    view.focus_requests.set_cursor(seat, request.key);
                }
            }
            if let Some(request) = view.focus_requests.first() {
                tree.request_anim_frame(request.surface);
            }
        }
        for (surface, seat, key, range) in range_edits {
            let control = &mut self.controls[id];
            let Behavior::TreeView(view) = &mut control.behavior else {
                continue;
            };
            let modifiers = fret_core::Modifiers {
                shift: true,
                ..Default::default()
            };
            if let Some((value, cursor)) = view.select_value(
                tree,
                &control.value_state.accepted,
                &key,
                seat,
                (modifiers, range.fallback_anchor),
            ) {
                let origin = EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source: range.source,
                };
                self.submit_tree_selection(tree, store, id, origin, value, Some(cursor));
            }
        }
        self.update_tree_hover(tree, id, None);
        self.project(tree, id);
        if let Some(rows) = self.tree_view_mut(id).and_then(|view| view.rows.as_mut()) {
            rows.pool.flush(tree, store)?;
        }
        self.settle_logical_focus(tree);
        Ok(())
    }

    pub(crate) fn tree_view_layout_changed(&self, tree: &UiTree) -> bool {
        self.tree_views
            .iter()
            .any(|&id| self.tree_view_needs_layout(tree, id))
    }

    fn tree_view_needs_layout(&self, tree: &UiTree, id: ControlId) -> bool {
        self.tree_view(id).is_some_and(|view| {
            let root = self.controls[id].root;
            let focus = view.focus_requests.first();
            view.rename.as_ref().is_some_and(|rename| {
                !view.rename_is_eligible(tree, root, rename)
                    || (tree.focused_for_seat(rename.seat) != Some(rename.editor)
                        && tree.marked_range_utf16(rename.editor).is_none())
            }) || view
                .pending_skin
                .as_ref()
                .is_some_and(|pending| pending.should_retry(tree, view.row_height))
                || view.rows.as_ref().is_some_and(|rows| {
                    if rows.drags.iter().any(|drag| {
                        !drag.is_current(tree, &rows.pool)
                            || drag
                                .hover
                                .is_some_and(|hover| !rows.hover_is_current(tree, drag, hover))
                    }) {
                        return true;
                    }
                    if let Some(failed) = &rows.failed_window {
                        // Keep dirty rows and queued reveals for the next viable window.
                        return failed.viewport != rows.viewport(tree, view.row_height)
                            || rows.skin.capacity != Some(failed.capacity)
                            || failed.model_revision != rows.model_revision
                            || failed.focus_sequence != focus.map(|request| request.sequence)
                            || focus.is_some_and(|request| !request.is_current(tree, root))
                            || failed.pinned
                                != rows.pinned_indices(tree, &view.model, view.rename.as_ref());
                    }
                    focus.is_some()
                        || rows.dirty
                        || rows.pending_scroll.is_some()
                        || rows.last_viewport != Some(rows.viewport(tree, view.row_height))
                })
        })
    }

    pub(crate) fn sync_tree_view_layout(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if !self.owns(tree, store) {
            return;
        }
        let mut trees: SmallVec<[_; 4]> = self.tree_views.iter().copied().collect();
        trees.sort_unstable();
        for id in trees {
            if self.tree_view_needs_layout(tree, id) {
                let _ = self.refresh_tree_view(tree, store, id);
            }
        }
    }

    pub(super) fn sync_tree_view(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        view.sync_selection(&control.value_state.accepted);
        let mut keys = NAV_KEYS;
        keys.set(
            ControlKeys::DELETE,
            control.actions.contains_key(&("delete", control.root)),
        );
        activation(tree, control.root, FocusMode::All, keys);
        if let Some(rows) = &mut view.rows {
            if !view.swipe_toggle {
                rows.retire_swipe(tree);
            }
            for parts in rows.live.values() {
                activation(tree, parts.item, FocusMode::Accessibility, NAV_KEYS);
                if let Some(trigger) = parts.trigger {
                    activation(tree, trigger, FocusMode::None, ControlKeys::empty());
                }
                if let Some(toggle) = parts.toggle {
                    activation(tree, toggle, FocusMode::None, ControlKeys::empty());
                }
            }
        }
    }

    pub(super) fn prepare_tree_view_pool_reloads(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
    ) -> Result<TreeViewPoolReloads, BlueprintError> {
        let mut plans = SmallVec::new();
        for &id in &self.tree_views {
            let control = &self.controls[id];
            if control.mount_instance != Some(mount.root_instance()) {
                continue;
            }
            let Some(view) = self.tree_view(id) else {
                continue;
            };
            let Some(rows) = &view.rows else { continue };
            if tree.parent(rows.canvas) != Some(rows.host.content)
                || ![control.root, rows.host.content, rows.host.viewport]
                    .into_iter()
                    .all(|node| candidate.retains(node))
            {
                continue;
            }
            if candidate.has_tree()
                && !candidate.controllers(tree, TREE_VIEW.tag).any(|next| {
                    next.previous() == Some(control.root)
                        && next
                            .owned_parts(tree, mount)
                            .find(|part| part.is_part(CONTENT.0))
                            .is_some_and(|part| {
                                part.is_host_container()
                                    && part.previous() == Some(rows.host.content)
                                    && next
                                        .vertical_scroll_viewport(&part, tree, mount, store)
                                        .is_some_and(|(viewport, _)| {
                                            viewport == Some(rows.host.viewport)
                                        })
                            })
                })
            {
                continue;
            }
            let skin = view.skin_override.clone().or_else(|| {
                TreeViewSkin::from_properties(
                    candidate.program(),
                    |name| candidate.property(store, control.root, name),
                    |name| candidate.resolve_entry_template(control.root, name),
                )
            });
            let Some(skin) = skin.filter(|skin| rows.skin.shares_pool_layout(skin)) else {
                continue;
            };
            let themes = candidate.row_themes(rows.host.content, &skin.module);
            let same_source = Arc::ptr_eq(&rows.skin.module, &skin.module)
                && rows.pool.has_theme_overrides(store, &themes);
            let row_height = row_height(
                candidate
                    .property(store, control.root, "row-height")
                    .as_ref(),
            );
            if same_source
                && (rows.skin.overscan != skin.overscan || view.row_height != row_height)
                && !view.model.visible.is_empty()
            {
                let axis = view
                    .axis_for_height(&view.model, row_height)
                    .map_err(tree_admission_error)?;
                let (offset, extent, _) = rows.viewport(tree, row_height);
                let pins = rows.pinned_indices(tree, &view.model, view.rename.as_ref());
                let plan = plan_tree_window(&axis, offset, extent, &skin, &pins)
                    .map_err(pool_admission_error)?;
                let mut indices: Vec<_> = plan.indices().collect();
                indices.sort_unstable();
                let mut string_row_key = rows.string_row_key;
                let seeds: Vec<_> = indices
                    .iter()
                    .map(|&index| {
                        let entry = &view.model.entries[view.model.visible[index]];
                        let key = entry.key.to_value();
                        let key = if !rows.pool.accepts_field_value(store, 0, &key) {
                            string_row_key = true;
                            UiValue::from(entry.key.focus_key())
                        } else {
                            key
                        };
                        (
                            entry.key.clone(),
                            [key, UiValue::from(entry.row.label.as_str())],
                        )
                    })
                    .collect();
                let prepared = rows
                    .pool
                    .prepare_window(
                        tree,
                        store,
                        rows.canvas,
                        seeds
                            .iter()
                            .map(|(key, fields)| (key.clone(), fields.as_slice())),
                        false,
                    )
                    .map_err(pool_admission_error)?;
                for template in prepared.new_templates() {
                    RowParts::validate(store, template).map_err(tree_admission_error)?;
                }
                plans.push(TreeViewPoolReload {
                    control: id,
                    skin,
                    prepared: ResidentPoolUpdate::Window {
                        prepared: Box::new(prepared),
                        indices,
                        string_row_key,
                        axis,
                    },
                });
                continue;
            }
            let prepared = if same_source && rows.skin.matches(&skin) {
                rows.pool.prepare_resident_flush(tree, store)
            } else {
                rows.pool.prepare_module_reload_with_themes(
                    tree,
                    store,
                    Arc::clone(&skin.module),
                    themes,
                )
            };
            if let Some(prepared) = prepared.map_err(pool_admission_error)? {
                plans.push(TreeViewPoolReload {
                    control: id,
                    skin,
                    prepared: ResidentPoolUpdate::Source(prepared),
                });
            }
        }
        Ok(plans)
    }

    pub(super) fn prepare_tree_view_pool_mounts(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
        reloads: &TreeViewPoolReloads,
    ) -> Result<TreeViewPoolMounts, BlueprintError> {
        let mut candidates = SmallVec::<[_; 2]>::new();
        let mut plans = SmallVec::new();
        for node in candidate.controllers(tree, TREE_VIEW.tag) {
            let previous = node
                .previous()
                .and_then(|node| self.mount_control(mount.root_instance(), node));
            if reloads
                .iter()
                .any(|reload| Some(reload.control) == previous)
            {
                continue;
            }
            let view = previous.and_then(|id| self.tree_view(id));
            let skin = match view.and_then(|view| view.skin_override.clone()) {
                Some(skin) => skin,
                None => {
                    let Some(name) = node.property(store, "row-template") else {
                        continue;
                    };
                    let Some(name) = name.as_str().filter(|name| !name.trim().is_empty()) else {
                        continue;
                    };
                    let skin = TreeViewSkin::from_properties(
                        candidate.program(),
                        |property| node.property(store, property),
                        |name| node.resolve_entry_template(name),
                    );
                    let Some(skin) = skin else {
                        if !candidate.reloading() || node.read_binding("row-template").is_some() {
                            continue;
                        }
                        return Err(BlueprintError::new(
                            node.span(),
                            format!("unknown tree row template `{name}`"),
                        ));
                    };
                    skin
                }
            };
            let content = node
                .owned_parts(tree, mount)
                .find(|part| part.is_part(CONTENT.0))
                .filter(|part| part.is_host_container())
                .ok_or_else(|| {
                    BlueprintError::new(node.span(), "tree view `content` must be a host slot")
                })?;
            let (viewport, height) = node
                .vertical_scroll_viewport(&content, tree, mount, store)
                .ok_or_else(|| {
                    BlueprintError::new(
                        node.span(),
                        "tree view `content` must be in a vertical scroll viewport",
                    )
                })?;
            let themes = content.row_themes(mount, &skin.module);
            let old_rows = view.and_then(|view| view.rows.as_ref());
            if old_rows.is_some_and(|rows| {
                content.previous() == Some(rows.host.content)
                    && viewport == Some(rows.host.viewport)
                    && tree.parent(rows.canvas) == Some(rows.host.content)
                    && rows.skin.matches(&skin)
                    && rows.pool.has_theme_overrides(store, &themes)
            }) {
                continue;
            }
            let mut window = Vec::new();
            let mut seeds = Vec::new();
            if let Some(view) = view.filter(|view| !view.model.visible.is_empty()) {
                let row_height = row_height(node.property(store, "row-height").as_ref());
                let axis = view
                    .axis_for_height(&view.model, row_height)
                    .map_err(tree_admission_error)?;
                let (offset, measured) = viewport.map_or((0.0, None), |viewport| {
                    let offset = old_rows
                        .filter(|rows| rows.host.viewport == viewport)
                        .map_or(f64::from(tree.scroll_offset(viewport)[1]), |rows| {
                            rows.viewport(tree, row_height).0
                        });
                    let measured = tree
                        .style(viewport)
                        .filter(|style| style.height == height)
                        .and_then(|_| tree.scroll_viewport_rect(viewport))
                        .map(|rect| rect.height);
                    (offset, measured)
                });
                let extent = measured
                    .filter(|&height| height > 0.0)
                    .unwrap_or(match height {
                        Length::Px(height) if height > 0.0 => height,
                        _ => row_height,
                    });
                let plan = match plan_tree_window(&axis, offset, f64::from(extent), &skin, &[]) {
                    Ok(plan) => plan,
                    Err(VirtualRowPoolError::Capacity(_)) if !candidate.reloading() => {
                        // The visible window can fit after a smaller viewport is measured.
                        plans.push(TreeViewPoolMount {
                            anchor: node.anchor(),
                            previous,
                            skin,
                            window: None,
                        });
                        continue;
                    }
                    Err(error) => return Err(pool_admission_error(error)),
                };
                window.extend(plan.indices());
                window.sort_unstable();
                for &index in &window {
                    let entry = &view.model.entries[view.model.visible[index]];
                    seeds.push((
                        Some(entry.key.clone()),
                        [
                            entry.key.to_value(),
                            UiValue::from(entry.row.label.as_str()),
                        ],
                        entry
                            .key
                            .as_str()
                            .is_none()
                            .then(|| UiValue::from(entry.key.focus_key())),
                    ));
                }
            }
            if seeds.is_empty() {
                seeds.push((
                    None,
                    [RowKey::default().to_value(), UiValue::from("")],
                    None,
                ));
            }
            if let Some(rows) = old_rows {
                rows.pool.stage_retirement(tree, store);
            }
            candidates.push((
                node.anchor(),
                previous,
                skin,
                themes,
                candidate.effective_rtl(tree, store, &content),
                window,
                seeds,
            ));
        }
        for (anchor, previous, skin, themes, rtl, window, seeds) in candidates {
            let pool = Rows::new_pool(mount.presenting_surface(), &skin);
            let prepared = pool
                .prepare_initial_window(
                    tree,
                    store,
                    (themes, rtl),
                    seeds.iter().map(|(key, fields, fallback)| {
                        (
                            key.clone(),
                            fields.as_slice(),
                            fallback.as_ref().map(|value| (0, value)),
                        )
                    }),
                    |store, template| {
                        RowParts::validate(store, template).map_err(tree_admission_error)
                    },
                )
                .map_err(pool_admission_error)?;
            plans.push(TreeViewPoolMount {
                anchor,
                previous,
                skin,
                window: Some(NewTreePool {
                    pool,
                    prepared,
                    indices: window,
                }),
            });
        }
        Ok(plans)
    }

    pub(super) fn publish_tree_view_pool_mounts(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        plans: TreeViewPoolMounts,
    ) {
        for TreeViewPoolMount {
            anchor,
            previous,
            skin,
            window,
        } in plans
        {
            let attached = anchor.node().and_then(|root| {
                let id = self.mount_control(mount.root_instance(), root)?;
                Some((root, id, self.tree_view_host(tree, mount, id).ok()?))
            });
            let Some(NewTreePool {
                pool,
                prepared,
                indices,
            }) = window
            else {
                if let Some((_, id, host)) = attached
                    && let Some(view) = self.tree_view_mut(id)
                {
                    view.pending_skin = Some(PendingSkin {
                        host,
                        skin,
                        last_viewport: host.measure(tree, None, view.row_height),
                        last_row_height: view.row_height,
                    });
                }
                continue;
            };
            if let Some(previous) = previous.filter(|&id| self.tree_view(id).is_some()) {
                self.retire_tree_view(tree, store, previous);
            }
            let Some((root, id, host)) = attached else {
                continue;
            };
            let mut rows =
                Rows::attach_pool(tree, host, skin, pool).expect("admitted tree row host");
            rows.string_row_key = prepared.used_fallback();
            rows.pool
                .publish_initial_window(tree, store, rows.canvas, prepared);
            let Behavior::TreeView(view) = &mut self.controls[id].behavior else {
                unreachable!("admitted tree view");
            };
            let axis = view.axis().expect("admitted row geometry");
            rows.drag_kind = view.drag_kind.or(rows.skin.drag_kind);
            tree.node_mut(rows.canvas)
                .and_then(|mut canvas| {
                    canvas.edit_style(|style| {
                        style.height = Length::Px(axis.total_size() as f32);
                    })
                })
                .expect("admitted tree canvas");
            rows.bind_window(tree, &view.model, &axis, view.indentation, indices)
                .expect("admitted tree row parts");
            rows.install_owners(tree, &view.model, &mut self.owners, root, id);
            view.rows = Some(rows);
            view.pending_skin = None;
            self.project(tree, id);
        }
    }

    pub(super) fn publish_tree_view_pool_reloads(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        plans: impl IntoIterator<Item = TreeViewPoolReload>,
    ) {
        for TreeViewPoolReload {
            control,
            skin,
            prepared,
        } in plans
        {
            let root = self.controls[control].root;
            let Behavior::TreeView(view) = &mut self.controls[control].behavior else {
                unreachable!("prepared tree view");
            };
            let current_axis = view.axis().ok();
            let rows = view.rows.as_mut().expect("prepared tree view pool");
            if tree.parent(rows.canvas) != Some(rows.host.content) {
                continue;
            }
            rows.dirty |= rows.skin.overscan != skin.overscan;
            rows.skin = skin;
            rows.failed_window = None;
            view.pending_skin = None;
            match prepared {
                ResidentPoolUpdate::Source(prepared) => {
                    rows.pool.publish_module_reload(tree, store, prepared);
                    // The cascade may have rewritten properties owned by the virtual layout.
                    if let Some(axis) = &current_axis {
                        for (key, &parts) in &rows.live {
                            if let Some(entry) = view.model.get(key)
                                && let Some(visible) = entry.visible
                                && let Some(row) = rows.pool.row_mount(key)
                            {
                                let _ = Rows::position_row(
                                    tree,
                                    row.root(),
                                    parts,
                                    axis,
                                    visible.index,
                                    entry.depth as f32 * view.indentation,
                                );
                            }
                        }
                    }
                }
                ResidentPoolUpdate::Window {
                    prepared,
                    indices,
                    string_row_key,
                    axis,
                } => {
                    let previous: SmallVec<[_; 32]> = rows.by_node.keys().copied().collect();
                    rows.pool.publish_window(tree, store, *prepared);
                    rows.string_row_key = string_row_key;
                    rows.bind_window(tree, &view.model, &axis, view.indentation, indices)
                        .expect("admitted tree row window");
                    for node in previous
                        .into_iter()
                        .filter(|node| !rows.by_node.contains_key(node))
                    {
                        tree.clear_logical_focus_item(node);
                        self.owners.remove(&node);
                    }
                    rows.install_owners(tree, &view.model, &mut self.owners, root, control);
                    self.project(tree, control);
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
        let control = &self.controls[id];
        let Behavior::TreeView(view) = &control.behavior else {
            return;
        };
        let skin = view
            .skin_override
            .clone()
            .or_else(|| TreeViewSkin::authored(mount, store, control.root));
        let (Some(skin), Ok(host)) = (skin, self.tree_view_host(tree, mount, id)) else {
            self.retire_tree_view(tree, store, id);
            return;
        };
        let live_host =
            |rows: &Rows| rows.host == host && tree.parent(rows.canvas) == Some(host.content);
        let current_skin = view
            .rows
            .as_ref()
            .is_some_and(|rows| live_host(rows) && rows.skin.matches(&skin));
        if store.publication_stage().is_some() {
            if view.rows.as_ref().is_some_and(|rows| !live_host(rows)) {
                self.retire_tree_view(tree, store, id);
            }
            if current_skin && let Some(view) = self.tree_view_mut(id) {
                view.pending_skin = None;
            }
            return;
        }
        let view = self.tree_view(id).expect("mounted tree view");
        if current_skin {
            if let Some(view) = self.tree_view_mut(id) {
                view.pending_skin = None;
            }
        } else if !view
            .pending_skin
            .as_ref()
            .is_some_and(|pending| pending.host == host && pending.skin.matches(&skin))
        {
            self.try_tree_view_skin(tree, store, Some(mount), id, host, skin);
        }
        let _ = self.refresh_tree_view(tree, store, id);
    }

    pub(super) fn flush_tree_view_selectors(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) {
        if !tree.has_pending_selector_changes(|_| true) {
            return;
        }
        for &id in &self.tree_views {
            let control = &mut self.controls[id];
            if control.mount_instance == Some(mount.root_instance())
                && let Behavior::TreeView(view) = &mut control.behavior
                && let Some(rows) = &mut view.rows
            {
                rows.pool.flush_admitted_selectors(tree, store);
            }
        }
    }

    pub(super) fn retire_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        tree.clear_logical_focus_cursors(self.controls[id].root);
        self.cancel_tree_rename(tree, id, false);
        if let Some(view) = self.tree_view_mut(id) {
            view.pending_skin = None;
            view.focus_requests.clear();
            view.typeahead.clear();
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
        let modifiers = tree.input_modifiers();
        let mut range_reveal_pending = false;
        let key = if target == control.root {
            if matches!(
                source,
                ChangeSource::Mouse | ChangeSource::Touch | ChangeSource::Pen | ChangeSource::Ray3D
            ) {
                return None;
            }
            if let Some(request) = view
                .focus_request(seat)
                .filter(|request| request.is_current(tree, control.root))
            {
                if !view.multiple || !modifiers.shift || source != ChangeSource::Keyboard {
                    return None;
                }
                range_reveal_pending = true;
                request.key.clone()
            } else {
                view.active_entry(&control.accepted, seat)?.key.clone()
            }
        } else {
            view.row_typed_key(target)?.clone()
        };
        let info = view
            .row_info_by_key(&key)
            .filter(|_| view.topology(tree).eligibility(&key).is_selectable())?;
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
            Some(TOGGLE) => {
                let toggle = view.toggle_target(tree, surface, seat, &key)?;
                let checked = !tree.pseudo_state(toggle).contains(PseudoState::CHECKED);
                self.emit_tree_toggle(
                    tree,
                    id,
                    EditOrigin {
                        target: toggle,
                        surface,
                        seat,
                        source,
                    },
                    &key,
                    checked,
                )
            }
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
                let control = self.controls.get_mut(id)?;
                let Behavior::TreeView(view) = &mut control.behavior else {
                    return None;
                };
                if !range_reveal_pending {
                    view.cancel_focus_request(seat);
                    view.focus_requests.set_cursor(seat, key.clone());
                }
                let proposal = view.select_value(
                    tree,
                    &control.value_state.accepted,
                    &key,
                    seat,
                    (modifiers, None),
                );
                let origin = EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source,
                };
                let selection = proposal.and_then(|(value, cursor)| {
                    self.submit_tree_selection(tree, store, id, origin, value, Some(cursor))
                });
                let activation = (activate && !range_reveal_pending)
                    .then(|| {
                        self.emit_control_action(
                            tree,
                            id,
                            crate::EditOrigin {
                                target: root,
                                surface,
                                seat,
                                source,
                            },
                            "activate",
                            Some(key.to_value()),
                        )
                    })
                    .flatten();
                selection.or(activation)
            }
        }
    }

    fn submit_tree_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        value: UiValue,
        cursor: Option<SeatSelectionCursor<RowKey>>,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || !tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                Interaction::Edit,
            )
        {
            return None;
        }
        let reason = ChangeReason::Programmatic;
        let key = self.begin_edit(tree, id, origin, reason)?;
        self.tree_view_mut(id)?.pending_cursor = cursor.map(|cursor| (key, cursor));
        self.preview_edit(
            tree,
            id,
            EditProposal::absolute(value, EditPhase::Commit, reason),
        )?;
        self.submit(tree, store, id)
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_tree_from_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        (key, expanded): (&RowKey, bool),
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        if !self
            .set_tree_row_expanded_by_key(tree, store, id, key, expanded)
            .ok()?
        {
            return None;
        }
        let root = self.controls[id].root;
        let payload = UiValue::Object(Arc::new(
            [
                ("key".into(), key.to_value()),
                ("expanded".into(), UiValue::Bool(expanded)),
            ]
            .into(),
        ));
        self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target: root,
                surface,
                seat,
                source,
            },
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
        let key = self.tree_view(id)?.row_typed_key(request.target)?.clone();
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
        if matches!(input.event, InputEvent::WindowFocus(_)) {
            self.note_tree_surface_presentation_changed(input.surface);
        }
        if let Some((id, before)) = input.before.and_then(|node| self.target(input.tree, node))
            && let Some(view) = self.tree_view_mut(id)
            && view
                .focus_request(seat)
                .is_some_and(|request| !request.is_current(input.tree, before))
        {
            view.focus_requests.note_focus_ownership_changed(seat);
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
            self.route_tree_hover(input);
        }
        if self.route_tree_swipe(input) {
            return true;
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
                .is_some_and(|rename| {
                    rename.editor == before
                        && rename.seat == seat
                        && rename.surface == input.surface
                })
        {
            let keyboard = match input.event {
                InputEvent::KeyDown {
                    stroke,
                    repeat: false,
                } if !stroke.modifiers.shortcut() => Some(&stroke.key),
                _ => None,
            };
            if !input.composing && matches!(keyboard, Some(KeyCode::Enter | KeyCode::NumpadEnter)) {
                self.commit_tree_rename(input.tree, input.store, id, true);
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
            if matches!(input.event, InputEvent::WindowFocus(false)) {
                self.cancel_tree_rename(input.tree, id, false);
                self.project(input.tree, id);
            } else if !input.cleanup_only
                && input.tree.focused_for_seat(seat) != Some(before)
                && input.tree.marked_range_utf16(before).is_none()
            {
                self.commit_tree_rename(input.tree, input.store, id, false);
            }
            return false;
        }
        if input.cleanup_only {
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
                && let Some(key) = view.row_typed_key(node).cloned()
                && view.topology(input.tree).eligibility(&key).is_selectable()
            {
                let root = self.controls[id].root;
                let _ = input.tree.set_focus_for_seat(input.surface, seat, root);
                let swiping = self
                    .begin_tree_swipe(input, id, node, pointer, &key)
                    .is_some();
                if let Some(view) = self.tree_view_mut(id) {
                    view.cancel_focus_request(seat);
                    view.focus_requests.set_cursor(seat, key);
                }
                if !swiping {
                    self.arm_tree_drag(
                        input.tree,
                        id,
                        node,
                        input.surface,
                        (input.pointer_device, pointer),
                    );
                }
                self.project(input.tree, id);
                return swiping;
            }
            return false;
        }
        let shoulder = match input.key() {
            Some(KeyCode::GamepadL1) => Some(NavDirection::Up),
            Some(KeyCode::GamepadR1) => Some(NavDirection::Down),
            _ => None,
        };
        if let Some(direction) = shoulder
            && let Some((id, _)) = input.before.and_then(|node| self.target(input.tree, node))
        {
            return self.reorder_tree_item(
                input.tree,
                input.surface,
                id,
                seat,
                direction,
                ChangeSource::Gamepad,
            );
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
        if let InputEvent::KeyDown { stroke, .. } = input.event {
            if stroke.primary_letter_for(input.tree.shortcut_platform(), b'a') {
                return self.select_all_tree(input, id);
            }
            if !stroke.modifiers.shortcut()
                && matches!(&stroke.key, KeyCode::Character(text) if text == "*")
            {
                return self.expand_tree_siblings(input, id);
            }
            if stroke.modifiers.alt
                && !stroke.modifiers.ctrl
                && !stroke.modifiers.meta
                && !stroke.modifiers.shift
                && let KeyCode::Arrow(direction @ (NavDirection::Up | NavDirection::Down)) =
                    stroke.key
            {
                let source = input.source();
                return self.reorder_tree_item(
                    input.tree,
                    input.surface,
                    id,
                    seat,
                    direction,
                    source,
                );
            }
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
            let topology = view.topology(input.tree);
            let mut selected = row_keys(&control.accepted).peekable();
            let had_selection = selected.peek().is_some();
            let mut seen = FxHashSet::default();
            let mut keys: Vec<_> = selected
                .filter(|key| topology.live_model_row(key) && seen.insert(key.clone()))
                .map(|key| key.to_value())
                .collect();
            if !had_selection
                && view.focus_request(seat).is_none()
                && let Some(entry) = view.active_entry(&control.accepted, seat)
                && topology.focusable(&entry.key)
            {
                keys.push(entry.key.to_value());
            }
            return !keys.is_empty()
                && self
                    .emit_control_action(
                        input.tree,
                        id,
                        crate::EditOrigin {
                            target: control.root,
                            surface: input.surface,
                            seat,
                            source: ChangeSource::Keyboard,
                        },
                        "delete",
                        Some(UiValue::List(keys.into_iter().collect())),
                    )
                    .is_some();
        }
        self.navigate_tree_view(input, id, node, &key)
    }

    fn begin_tree_swipe(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        node: NodeId,
        pointer: PointerId,
        key: &RowKey,
    ) -> Option<()> {
        let view = self.tree_view(id)?;
        let surface = input.surface;
        let seat = input.event.seat();
        if !view.swipe_toggle
            || !input.physical_pointer
            || self.part_owner(node).map(|owner| owner.part) != Some(TOGGLE)
            || view.toggle_target(input.tree, surface, seat, key) != Some(node)
            || self.control_action_route(id, node, "toggle").is_none()
        {
            return None;
        }
        let rows = view.rows.as_ref()?;
        if rows
            .swipe
            .as_ref()
            .is_some_and(|swipe| swipe.is_current(input.tree, &rows.pool))
        {
            return None;
        }
        let source = input.tree.occupant_id(node)?;
        let slot = rows.pool.slot_token(key)?;
        let gesture = input.tree.pointer_gesture_for_device(
            surface,
            input.pointer_device,
            pointer,
            PointerButton::Primary,
        )?;
        let last = input.tree.gesture_arena().sequence(gesture)?.last;
        let candidate = self
            .register_control_gesture(
                input.tree,
                gesture,
                id,
                node,
                GestureSpec::AxisDrag {
                    axis: DragAxis::Vertical,
                    slop: 0.0,
                },
                true,
            )
            .ok()?;
        if !input.tree.capture_gesture_edit_pointer(
            gesture,
            candidate,
            PointerCapture {
                id: pointer,
                target: node,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            },
            PointerLockCursor::Visible,
        ) {
            input.tree.cancel_gesture_candidate(gesture, candidate);
            return None;
        }
        let checked = !input.tree.pseudo_state(node).contains(PseudoState::CHECKED);
        self.tree_view_mut(id)?.rows.as_mut()?.swipe = Some(RowSwipe {
            contact: (input.pointer_device, pointer),
            surface,
            source,
            slot,
            gesture,
            checked,
            last,
            visited: std::iter::once(key.clone()).collect(),
        });
        self.emit_tree_toggle(
            input.tree,
            id,
            EditOrigin {
                target: node,
                surface,
                seat,
                source: pointer.source(),
            },
            key,
            checked,
        );
        Some(())
    }

    fn route_tree_swipe(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let surface = input.surface;
        let seat = input.event.seat();
        let pointer = match *input.event {
            InputEvent::PointerMove { id, .. }
            | InputEvent::PointerCancel { id }
            | InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => id,
            InputEvent::WindowFocus(false) => {
                self.cancel_tree_swipes(input.tree, surface);
                return false;
            }
            InputEvent::Cancel {
                seat: SeatId::PRIMARY,
                ..
            } => {
                return self.cancel_tree_swipes(input.tree, surface);
            }
            InputEvent::KeyDown { ref stroke, .. }
                if stroke.key == KeyCode::Escape
                    && !stroke.modifiers.shortcut()
                    && !input.composing =>
            {
                return self.cancel_tree_swipes(input.tree, surface);
            }
            _ => return false,
        };
        let Some(capture) = input.capture_before.filter(|capture| capture.id == pointer) else {
            return false;
        };
        let Some(owner) = self
            .part_owner(capture.target)
            .filter(|owner| owner.part == TOGGLE)
        else {
            return false;
        };
        let id = owner.control;
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        let Some(rows) = &mut view.rows else {
            return false;
        };
        let Some(swipe) = rows.swipe.as_ref().filter(|swipe| {
            (swipe.surface, swipe.contact, swipe.source.node)
                == (surface, (input.pointer_device, pointer), capture.target)
        }) else {
            return false;
        };
        match *input.event {
            InputEvent::PointerMove { .. }
                if !input.cleanup_only && swipe.is_current(input.tree, &rows.pool) => {}
            _ => {
                rows.retire_swipe(input.tree);
                return true;
            }
        }
        let checked = swipe.checked;
        let Some(crossed) = view.visit_swipe_rows(input) else {
            return true;
        };
        for (_, key, target) in crossed {
            self.emit_tree_toggle(
                input.tree,
                id,
                EditOrigin {
                    target,
                    surface,
                    seat,
                    source: pointer.source(),
                },
                &key,
                checked,
            );
        }
        true
    }

    fn cancel_tree_swipes(&mut self, tree: &mut UiTree, surface: NodeId) -> bool {
        let mut cancelled = false;
        for &id in &self.tree_views {
            if let Behavior::TreeView(view) = &mut self.controls[id].behavior
                && let Some(rows) = &mut view.rows
                && rows
                    .swipe
                    .as_ref()
                    .is_some_and(|swipe| swipe.surface == surface)
            {
                rows.retire_swipe(tree);
                cancelled = true;
            }
        }
        cancelled
    }

    fn emit_tree_toggle(
        &self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        key: &RowKey,
        checked: bool,
    ) -> Option<EditKey> {
        let payload = UiValue::Object(Arc::new(
            [
                ("key".into(), key.to_value()),
                ("checked".into(), UiValue::Bool(checked)),
            ]
            .into(),
        ));
        self.emit_control_action(tree, id, origin, "toggle", Some(payload))
    }

    fn select_all_tree(&mut self, input: &mut RoutedInput<'_>, id: ControlId) -> bool {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        if !view.multiple {
            return false;
        }
        let seat = input.event.seat();
        let mut selection = std::mem::take(&mut view.selection);
        let mut delta = std::mem::take(&mut view.selection_delta);
        let topology = view.topology(input.tree);
        let cursor = view
            .active_entry(&control.value_state.accepted, seat)
            .filter(|entry| topology.focusable(&entry.key))
            .map(|entry| SeatSelectionCursor {
                anchor: Some(entry.key.clone()),
                range_head: Some(entry.key.clone()),
            });
        selection.select_all(&topology, &mut delta);
        let value = UiValue::List(
            topology
                .presentation_order()
                .filter(|key| selection.contains(*key))
                .map(RowKey::to_value)
                .collect(),
        );
        view.selection = selection;
        view.selection_delta = delta;
        view.selection_stamp = None;
        view.sync_selection(&control.value_state.accepted);
        let target = control.root;
        let source = input.source();
        self.submit_tree_selection(
            input.tree,
            input.store,
            id,
            EditOrigin {
                target,
                surface: input.surface,
                seat,
                source,
            },
            value,
            cursor,
        );
        true
    }

    fn expand_tree_siblings(&mut self, input: &mut RoutedInput<'_>, id: ControlId) -> bool {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let seat = input.event.seat();
        let Some(entry) = view.active_entry(&control.value_state.accepted, seat) else {
            return false;
        };
        let siblings = entry
            .parent
            .map_or(&view.model.roots, |parent| {
                &view.model.entries[parent].children
            })
            .clone();
        let Ok(changed) = view.set_expanded(input.tree, &siblings, true) else {
            return true;
        };
        if changed.is_empty() {
            return true;
        }
        let root = control.root;
        let source = input.source();
        let _ = self.refresh_tree_view(input.tree, input.store, id);
        for key in changed {
            self.emit_control_action(
                input.tree,
                id,
                crate::EditOrigin {
                    target: root,
                    surface: input.surface,
                    seat,
                    source,
                },
                "expand",
                Some(UiValue::Object(Arc::new(
                    [
                        ("key".into(), key.to_value()),
                        ("expanded".into(), UiValue::Bool(true)),
                    ]
                    .into(),
                ))),
            );
        }
        true
    }

    fn route_tree_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        text: &str,
    ) -> bool {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let now = Typeahead::input_time(input.tree);
        if !input
            .tree
            .occupant_id(control.root)
            .is_some_and(|owner| view.typeahead.push_for(input.tree, owner, now, text))
        {
            return false;
        }
        let seat = input.event.seat();
        let current = view
            .navigation_entry(
                input.tree,
                control.root,
                &control.value_state.accepted,
                seat,
            )
            .map(|entry| &entry.key);
        let topology = view.topology(input.tree);
        let next = view
            .typeahead
            .find_key(input.tree, &topology, current, |key| {
                view.model.get(key).map(|entry| entry.row.label.as_str())
            })
            .cloned();
        if let Some(key) = next
            && self.focus_tree_item_by_key(input.tree, input.surface, id, &key, seat)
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
        let shift = matches!(input.event, InputEvent::KeyDown { stroke, .. }
            if stroke.modifiers.shift);
        let extend = view.multiple
            && shift
            && matches!(key, KeyCode::Arrow(NavDirection::Up | NavDirection::Down))
            && matches!(input.event, InputEvent::KeyDown { stroke, .. }
                if !stroke.modifiers.shortcut());
        let range = extend.then(|| VirtualRange {
            fallback_anchor: view
                .focus_requests
                .range_anchor(input.tree, seat, || Some(entry.key.clone())),
            source: input.source(),
        });
        let topology = view.topology(input.tree);
        let focusable = |key: &&RowKey| topology.focusable(key);
        let next = match key {
            KeyCode::Home => topology.presentation_order().find(focusable),
            KeyCode::End => topology.presentation_order().rfind(focusable),
            KeyCode::PageUp | KeyCode::PageDown => {
                let (Some(rows), Ok(axis)) = (&view.rows, view.axis()) else {
                    return false;
                };
                let (_, extent, _) = rows.viewport(input.tree, view.row_height);
                let down = *key == KeyCode::PageDown;
                let current_offset = axis.prefix(current.index);
                let destination = if down {
                    current_offset + extent
                } else {
                    current_offset - extent
                };
                let band = axis
                    .lookup(destination)
                    .min(axis.band_count().saturating_sub(1));
                if down {
                    topology
                        .keys_in(band..axis.band_count())
                        .find(focusable)
                        .or_else(|| topology.presentation_order().rfind(focusable))
                } else {
                    topology
                        .keys_in(0..band + 1)
                        .rfind(focusable)
                        .or_else(|| topology.presentation_order().find(focusable))
                }
            }
            KeyCode::Arrow(direction @ (NavDirection::Up | NavDirection::Down)) => {
                TreeNavigation::default().navigate(&topology, Some(&entry.key), *direction)
            }
            KeyCode::Arrow(direction @ (NavDirection::Left | NavDirection::Right)) => {
                let expand = (*direction == NavDirection::Right) != rtl(input.tree, node);
                let expanded = current.end > current.index + 1;
                if expanded != expand
                    && !entry.children.is_empty()
                    && view.model.query.is_empty()
                    && topology.focusable(&entry.key)
                {
                    let key = entry.key.clone();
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
                    entry
                        .children
                        .iter()
                        .map(|&child| &view.model.entries[child].key)
                        .find(focusable)
                } else {
                    entry
                        .parent
                        .and_then(|parent| topology.focusable_ancestor(&view.model.entries[parent]))
                        .map(|parent| &parent.key)
                }
            }
            _ => return false,
        };
        if let Some(key) = next.cloned()
            && self.focus_tree_item_by_key(input.tree, input.surface, id, &key, seat)
        {
            let control = &mut self.controls[id];
            if let Behavior::TreeView(view) = &mut control.behavior {
                if let Some(range) = range {
                    view.focus_requests.set_range(seat, range);
                } else if !shift {
                    view.selection
                        .set_cursor(seat, SeatSelectionCursor::default());
                }
            }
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
                    .map(|entry| &entry.key)
            });
        let Some(key) = key.cloned() else {
            return false;
        };
        self.rename_tree_row_by_key(tree, store, surface, id, &key, seat)
    }

    fn start_tree_rename(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &RowKey,
        seat: SeatId,
    ) -> bool {
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let Some(entry) = view
            .model
            .get(key)
            .filter(|_| view.focus_requests.cursor(seat) == Some(key))
        else {
            return false;
        };
        let Some(editor) = view
            .rows
            .as_ref()
            .and_then(|rows| rows.bound_parts(tree, key))
            .and_then(|parts| parts.input)
        else {
            return false;
        };
        let Some(token) = view.slot_token_by_key(key) else {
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
        let baseline = entry.row.label.clone();
        let name_revision = entry.name_revision;
        let _ = tree
            .node_mut(editor)
            .and_then(|mut node| node.set_text(baseline.as_str()));
        let key = key.clone();
        let presenting = presenting_root(tree, self.controls[id].root);
        if let Some(view) = self.tree_view_mut(id) {
            view.rename = Some(Rename {
                key,
                baseline,
                name_revision,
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
            && tree.focus_surface(rename.seat) == Some(rename.surface)
            && live
            && tree.focused_for_seat(rename.seat) == Some(rename.editor)
        {
            let _ = tree.set_focus_for_seat(rename.surface, rename.seat, root);
        }
        tree.request_anim_frame(rename.surface);
    }

    fn commit_tree_rename(
        &mut self,
        tree: &mut UiTree,
        _store: &DataStore,
        id: ControlId,
        restore_focus: bool,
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
            && view.rename_is_eligible(tree, control.root, rename)
            && (!restore_focus || tree.focused_for_seat(rename.seat) == Some(rename.editor))
            && tree.marked_range_utf16(rename.editor).is_none()
            && !tree
                .semantic_flags(rename.editor)
                .contains(SemanticsFlags::SECRET)
            && view
                .model
                .get(&rename.key)
                .is_some_and(|entry| entry.name_revision == rename.name_revision)
            && let Some(edit) = tree.text_edit(rename.editor)
            && edit.draft() != rename.baseline.as_str()
            && let Some(&route) = control.actions.get(&("rename", control.root))
        {
            let payload = UiValue::Object(Arc::new(
                [
                    ("key".into(), rename.key.to_value()),
                    ("label".into(), UiValue::from(edit.draft())),
                ]
                .into_iter()
                .collect(),
            ));
            let input = fret_core::input::AuthoredEventInput {
                payload: Some(payload),
                source_kind: ChangeSource::Keyboard,
                seat: rename.seat,
                surface: tree.surface_origin(rename.surface),
                tx: TransactionId::allocate(),
                point: None,
                command_context: None,
            };
            route.dispatch(
                tree,
                control.root,
                rename.editor,
                &fret_core::EventKind::named("rename"),
                input,
            );
        }
        self.cancel_tree_rename(tree, id, restore_focus);
        self.project(tree, id);
    }

    /// Requests a sibling move using the same logical keys and cycle policy as a pointer drop.
    /// Hosts can bind this intent to gamepad commands without changing directional navigation.
    #[allow(clippy::too_many_arguments)]
    pub fn reorder_tree_item(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        direction: NavDirection,
        source: ChangeSource,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        if view.rename.is_some()
            || !view.model.query.is_empty()
            || tree.focus_surface(seat) != Some(surface)
            || !tree
                .focused_for_seat(seat)
                .is_some_and(|node| within(tree, node, control.root))
            || !tree.can_interact_for_seat(surface, seat, control.root, Interaction::Activate)
        {
            return false;
        }
        let Some(entry) = view.navigation_entry(tree, control.root, &control.accepted, seat) else {
            return false;
        };
        let keys = view.topology(tree).drag_keys(&entry.key, &view.selection);
        let siblings = entry.parent.map_or(&view.model.roots, |parent| {
            &view.model.entries[parent].children
        });
        let Some(position) = siblings
            .iter()
            .position(|&index| view.model.entries[index].key == entry.key)
        else {
            return false;
        };
        let target = match direction {
            NavDirection::Up => siblings[..position]
                .iter()
                .rev()
                .find_map(|&index| {
                    let entry = &view.model.entries[index];
                    (!entry.row.disabled && !keys.contains(&entry.key)).then_some(&entry.key)
                })
                .map(|target| (target, DropZone::Before)),
            NavDirection::Down => siblings[position + 1..]
                .iter()
                .find_map(|&index| {
                    let entry = &view.model.entries[index];
                    (!entry.row.disabled && !keys.contains(&entry.key)).then_some(&entry.key)
                })
                .map(|target| (target, DropZone::After)),
            _ => None,
        };
        let Some((target, zone)) = target else {
            return false;
        };
        if keys.is_empty()
            || !keys
                .iter()
                .all(|key| view.model.can_drop(key, target, zone))
        {
            return false;
        }
        self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target: control.root,
                surface,
                seat,
                source,
            },
            "drop",
            Some(tree_drop_value(&keys, target, zone)),
        )
        .is_some()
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
        let Some(drag) = view
            .rows
            .as_ref()
            .and_then(|rows| rows.drag_for_payload(tree, source, payload))
        else {
            return false;
        };
        drag.allows(tree, target, zone)
    }

    pub(super) fn emit_tree_drop(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        action_start: usize,
    ) {
        let Some(action) = tree
            .pending_actions()
            .iter()
            .skip(action_start)
            .find(|action| matches!(action, UiAction::DragDrop { .. }))
        else {
            return;
        };
        let UiAction::DragDrop {
            source,
            target,
            payload,
            zone,
            source_kind,
            ..
        } = action
        else {
            return;
        };
        let source_kind = *source_kind;
        let drop = source.and_then(|source| {
            let id = self.part_owner(*target)?.control;
            let control = self.state(id)?;
            let view = self.tree_view(id)?;
            if !control.actions.contains_key(&("drop", control.root)) {
                return None;
            }
            let drag = view
                .rows
                .as_ref()?
                .drag_for_payload(tree, source, payload)?;
            if !drag.allows(tree, *target, *zone) {
                return None;
            }
            let key = view.row_typed_key(*target)?;
            Some((id, control.root, tree_drop_value(&drag.keys, key, *zone)))
        });
        if let Some((id, root, value)) = drop {
            self.emit_control_action(
                tree,
                id,
                crate::EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source: source_kind,
                },
                "drop",
                Some(value),
            );
        }
    }

    fn route_tree_hover(&mut self, input: &mut RoutedInput<'_>) {
        let sample = TreeDragSample {
            surface: input.surface,
            device: input.pointer_device,
            event: input.event,
        };
        let affected: SmallVec<[_; 2]> = self
            .tree_views
            .iter()
            .copied()
            .filter(|&id| {
                self.tree_view(id)
                    .and_then(|view| view.rows.as_ref())
                    .is_some_and(|rows| rows.drags.iter().any(|drag| sample.matches(drag)))
            })
            .collect();
        for id in affected {
            if self.update_tree_hover(input.tree, id, Some(sample)) {
                self.project(input.tree, id);
            }
        }
    }

    fn arm_tree_drag(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        node: NodeId,
        surface: NodeId,
        contact: PointerContact,
    ) {
        let (device, pointer) = contact;
        if !tree
            .pointer_capture_for_device(device, pointer)
            .is_some_and(|capture| within(tree, capture.target, node))
        {
            return;
        }
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        let topology = view.topology(tree);
        let Some(rows) = &view.rows else {
            return;
        };
        let (Some(&token), Some(kind), Some(key), Some(source)) = (
            rows.draggable.get(&node),
            rows.drag_kind,
            rows.by_node.get(&node),
            tree.occupant_id(node),
        ) else {
            return;
        };
        if rows
            .drags
            .iter()
            .any(|drag| drag.contact == contact && drag.is_current(tree, &rows.pool))
        {
            return;
        }
        let (keys, payload) =
            if let Some(drag) = rows.drags.iter().find(|drag| drag.source == source) {
                (drag.keys.clone(), drag.payload.clone())
            } else {
                let keys = if tree.drag_source_active(node) {
                    std::iter::once(key.clone()).collect()
                } else {
                    topology.drag_keys(key, &view.selection)
                };
                if keys.is_empty() {
                    return;
                }
                let mut payload = if keys.len() > 1 {
                    DragPayload::with_handles(
                        kind,
                        keys.iter().map(|key| view.model.indices[key] as u64),
                    )
                } else {
                    DragPayload::new(kind, tree.semantics_id(node))
                };
                payload.text = key.as_str().map(Into::into);
                if payload.handles.len() > 1 {
                    tree.set_drag_source(node, Some(payload.clone()));
                }
                (keys, payload)
            };
        let Some(rows) = &mut view.rows else {
            return;
        };
        rows.drags.push(RowDrag {
            surface,
            contact,
            source,
            token,
            keys,
            payload,
            validation: Arc::new(Mutex::new(None)),
            transfer: None,
            hover: None,
            dwell: Duration::ZERO,
        });
        rows.register_drop_targets(tree, &view.model);
        Rows::attach_drop_validator(tree, rows.drags.last_mut().expect("armed row drag"));
    }

    fn update_tree_hover(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        sample: Option<TreeDragSample<'_>>,
    ) -> bool {
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        let Some(rows) = &mut view.rows else {
            return false;
        };
        let changed = rows.update_drags(tree, &view.model, sample);
        let expanding = rows.drags.iter().any(|drag| {
            drag.hover
                .and_then(|hover| hover.expand_key(&view.model, &rows.by_node))
                .is_some()
        });
        if expanding {
            let root = self.controls[id].root;
            if self.timed.insert(tree, id, root) && changed {
                tree.request_anim_frame(root);
            }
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
        if self.update_tree_hover(tree, id, None) {
            self.project(tree, id);
        }
        let Some(view) = self.tree_view_mut(id) else {
            return;
        };
        let Some(rows) = &mut view.rows else { return };
        let expanded: SmallVec<[_; 2]> = rows
            .drags
            .iter_mut()
            .filter_map(|drag| {
                let key = drag.hover?.expand_key(&view.model, &rows.by_node)?;
                drag.dwell = drag.dwell.saturating_add(elapsed);
                if drag.dwell < AUTO_EXPAND {
                    return None;
                }
                drag.dwell = Duration::ZERO;
                Some(key.clone())
            })
            .collect();
        for key in expanded {
            let _ = self.set_tree_row_expanded_by_key(tree, store, id, &key, true);
        }
    }
}
