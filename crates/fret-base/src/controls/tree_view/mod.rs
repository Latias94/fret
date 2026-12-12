mod drag_drop;
mod input;
mod model;
mod pool_reload;
mod projection;
mod rename;
mod row_pool;
mod swipe;

use std::{
    fmt,
    iter::successors,
    ops::Range,
    sync::{Arc, OnceLock},
};

use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, NavDirection, NodeId, OccupantId, PseudoState,
    SeatId, SeatSelectionCursor, SeatStamp, SelectionCore, SelectionDelta, TransactionId, UiAction,
    UiTree,
    behaviors::{Interaction, LogicalFocusRow, RowKey as TextRowKey, SelectionMode},
    input::{ControlKeys, DragKindId, DropZone, PointerButton},
    layout::Length,
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, SlotToken, UiValue, ValueKind, VirtualRowPool, VirtualRowPoolError,
    patch::{CompiledModule, MountedBlueprint},
    schema::{PartSpec, PropSpec, PropType, PropertyCoercion, PropertyCoercionSpec},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, RoutedInput, collection::row_keys, rtl, within};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlSpec, EditKey, EditOrigin,
    PartCardinality as Count, PartId, PortKind, RowKey, Typeahead,
    controls::{Behavior, drag_number::scalar},
    fuzzy::FuzzyMatch,
    projector::activation,
    registry::{CONTENT, INPUT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::PointerContact,
    spec::ControlPortSpec,
    virtual_axis::{ScrollAnchor, VirtualAxis, VirtualFocus, VirtualFocusRequest},
};

use drag_drop::RowDrag;
use model::{Entry, Model, TreeNavigation, Visible, row_height};
pub(super) use pool_reload::{TreeViewPoolMounts, TreeViewPoolReload, TreeViewPoolReloads};
use rename::Rename;
use row_pool::{PendingSkin, RowParts, Rows, plan_tree_window};
use swipe::RowSwipe;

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
    "data-tree-focused",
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
    metadata: crate::spec::TagMetadata {
        template_ref_props: &["row-template"],
        scalar_coercions: &[
            PropertyCoercionSpec::new("row-height", "row-height", PropertyCoercion::LengthPxToF64),
            PropertyCoercionSpec::new(
                "indentation",
                "indentation",
                PropertyCoercion::LengthPxToF64,
            ),
        ],
        ..crate::spec::TagMetadata::EMPTY
    },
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
        PropSpec::new("external-drop-kind", PropType::Value(ValueKind::I64)),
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
    /// Logical identity, stable when the retained node is recycled.
    pub key: Key,
    /// Display label used for filtering and rendering.
    pub label: SmolStr,
    /// Parent row's key, or `None` for a top-level row.
    pub parent: Option<Key>,
    /// Whether the branch is expanded in the unfiltered model.
    pub expanded: bool,
    /// Whether interactions such as selection and expansion are disabled.
    pub disabled: bool,
}

impl TreeRow {
    /// Creates an enabled, collapsed top-level row with a text key.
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
    external_drop_kinds: SmallVec<[DragKindId; 2]>,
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
            external_drop_kinds: SmallVec::new(),
        }
    }

    /// Requests extra rows on each side of the viewport, subject to slot capacity.
    #[must_use]
    pub fn with_overscan(mut self, overscan: usize) -> Self {
        self.overscan = overscan;
        self
    }

    /// Enables internal row transfers with the supplied drag kind.
    /// Reserved docking and external-file kinds disable internal transfers.
    #[must_use]
    pub fn with_drag_kind(mut self, kind: DragKindId) -> Self {
        self.drag_kind =
            (!matches!(kind, DragKindId::DOCK | DragKindId::EXTERNAL_FILES)).then_some(kind);
        self
    }

    /// Registers an additional transfer drag kind accepted as an external drop onto enabled rows.
    #[must_use]
    pub fn with_external_drop_kind(mut self, kind: DragKindId) -> Self {
        if !matches!(kind, DragKindId::DOCK | DragKindId::EXTERNAL_FILES)
            && !self.external_drop_kinds.contains(&kind)
        {
            self.external_drop_kinds.push(kind);
        }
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
        let template = match resolve(name) {
            Some(template) => template,
            None if module.is_entry_template(name) => name,
            None => return None,
        };
        let mut integer = |prop| property(prop).and_then(|value| value.as_i64());
        let capacity = integer("row-capacity")
            .map(|value| usize::try_from(value.max(1)).unwrap_or(usize::MAX));
        let overscan = usize::try_from(integer("row-overscan").unwrap_or(2).max(0))
            .unwrap_or(usize::MAX)
            .min(capacity.unwrap_or(Self::DEFAULT_ROW_BUDGET) - 1);
        let external_drop_kinds = integer("external-drop-kind")
            .and_then(|value| u32::try_from(value).ok())
            .map(DragKindId)
            .filter(|kind| !matches!(*kind, DragKindId::DOCK | DragKindId::EXTERNAL_FILES))
            .into_iter()
            .collect();
        Some(Self {
            module: Arc::clone(module),
            template: template.into(),
            capacity,
            overscan,
            drag_kind: None,
            external_drop_kinds,
        })
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.shares_pool_layout(other)
            && self.overscan == other.overscan
            && self.drag_kind == other.drag_kind
            && self.external_drop_kinds == other.external_drop_kinds
    }

    fn shares_pool_layout(&self, other: &Self) -> bool {
        self.template == other.template && self.capacity == other.capacity
    }
}

/// Failure to update a tree's logical model or its mounted row window.
#[derive(Debug)]
#[non_exhaustive]
pub enum TreeViewError {
    /// The live tree-view attachment or its content host is unavailable.
    Unavailable,
    /// Multiple rows have the same logical key.
    DuplicateKey(RowKey),
    /// A parent key is absent from the supplied rows.
    MissingParent(RowKey),
    /// The parent links form a cycle.
    Cycle,
    /// The row template fails an attachment or geometry requirement for a part.
    RowPart {
        /// Name of the offending or missing part.
        name: &'static str,
        /// Requirement reported by the template validator.
        requirement: &'static str,
    },
    /// The requested sizes or total scroll extent exceed the supported range.
    InvalidGeometry,
    /// Preparation or reconciliation of retained row slots failed.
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

/// A vertical guide segment in a row. Coordinates are fractions of the row's height.
#[derive(Debug, Clone, PartialEq)]
pub struct IndentGuideSpan {
    /// Text address of the ancestor whose depth this guide follows.
    pub ancestor: TextRowKey,
    /// Zero-based depth of the guide's ancestor.
    pub depth: usize,
    /// Vertical interval within this row, in fractions of its height.
    pub span: Range<f32>,
}

/// Indentation strokes for a visible row, ordered from outermost to innermost.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndentGuides {
    /// Ancestor guides that continue through or terminate in this row.
    pub spans: SmallVec<[IndentGuideSpan; 4]>,
}

/// Logical presentation metadata for a visible row, including unmounted rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct TreeRowInfo<'a> {
    /// Retained logical row, with its key and parent in the text address format.
    pub row: &'a TreeRow,
    /// Zero-based nesting depth in the logical tree.
    pub depth: usize,
    /// Zero-based index in the visible preorder traversal.
    pub index: usize,
    /// One-based position among visible siblings.
    pub position_in_set: usize,
    /// Number of visible siblings, including this row.
    pub size_of_set: usize,
    /// Whether this row currently exposes descendants, including during filtering.
    pub expanded: bool,
    /// Label match used for highlighting while a filter is active.
    pub matched: Option<&'a FuzzyMatch>,
}

/// Viewport-relative metadata for a presentation-only sticky parent.
#[derive(Debug, Clone, PartialEq)]
pub struct StickyParent {
    /// Text address of the logical row represented by this header.
    pub key: TextRowKey,
    /// Display label of the parent row.
    pub label: SmolStr,
    /// Zero-based nesting depth of the parent row.
    pub depth: usize,
    /// Logical-pixel offset from the viewport top, negative while being pushed out.
    pub offset: f64,
}

/// Retained tree state and a bounded projection of its logical rows.
///
/// [`Self::visible_typed_keys`] includes rows outside the viewport. For a live
/// tree node, look up [`Self::row_node_by_key`] after the row window is reconciled.
#[derive(Debug)]
pub struct TreeView {
    model: Model,
    row_revision: u64,
    rows: Option<Rows>,
    skin_override: Option<TreeViewSkin>,
    pending_skin: Option<Box<PendingSkin>>,
    row_height: f32,
    row_heights: FxHashMap<RowKey, f32>,
    variable_axis: OnceLock<Option<Arc<VirtualAxis>>>,
    indentation: f32,
    drag_kind: Option<DragKindId>,
    focus_requests: VirtualFocus<RowKey, SeatStamp>,
    active_cursor_seat: Option<SeatStamp>,
    projected_focus_seat: Option<SeatId>,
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
            row_revision: 0,
            rows: None,
            skin_override: None,
            pending_skin: None,
            row_height: 24.0,
            row_heights: FxHashMap::default(),
            variable_axis: OnceLock::new(),
            indentation: 0.0,
            drag_kind: None,
            focus_requests: VirtualFocus::stamped(),
            active_cursor_seat: None,
            projected_focus_seat: None,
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
        let indentation = crate::controls::drag_number::length_px_or_scalar(&prop("indentation"))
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
}

impl BaseRuntime {
    /// Borrows the retained tree model and realized row window for a tree-view controller.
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
}
