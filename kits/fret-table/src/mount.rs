mod gestures;
mod measurements;

pub use gestures::ColumnDropSlot;
use gestures::{PointerGesture, beyond_slop, edit_capture};
use measurements::ResidentMeasurements;
pub use measurements::RowMeasurementToken;

use crate::{AutoFitRequest, ColumnOrderChange, marquee::MarqueeViewport};

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    hash::Hash,
    iter::successors,
    marker::PhantomData,
    ops::Range,
    time::Duration,
};

use fret_base::{NodePool, NodeSlotToken, PoolChange, ScrollAlign, Typeahead, VirtualFocus};
use fret_core::{
    InputDeviceId, InputEvent, InputResponse, Modifiers, NodeId, NodeKind, NodeStyle, OccupantId,
    PointerButton, PointerFilter, PointerId, PseudoState, SeatId, SeatStamp, TransactionId,
    TreeError, UiTree,
    behaviors::{
        CollectionTopology, Interaction, ItemEligibility, NavDelegate, selection::LinearNavDelegate,
    },
    input::{DropZone, KeyCode, NavDirection, PointerCapture},
    layout::{Direction, EdgeInsets, Length, OverflowAnchor, Position},
    runtime::AxisSizing,
    semantics::{
        Orientation, SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole,
        SortDirection as SemanticSortDirection,
    },
};
use fret_data::{
    DataStore, ValueKind,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
    schema::{AdapterDescriptor, AdapterTopology, VirtualSourcePolicy},
};

use crate::{
    CellKey, ColumnKey, ColumnPin, DEFAULT_ROW_HEIGHT, RowKey, SelectionOp, SortDirection, Table,
    TableRowKey, TableRowMove, TableWindow, VisibleColumn, VisibleRow, WindowRequest,
    columns::center_x, finite, row_geometry::leading_group_height, seed_anchor, selection_op,
};

const ROW_HEIGHT_PROP: &str = "row_height";
const RESIZE_DIVIDER_KEY: &str = "data_table_resize";

/// Compile with this spec and enable `MountOptions::track_changes` when mounting.
/// `row_height` accepts a positive logical pixel length and defaults to 24.
/// A viewport with `role: .box` can share its parent table's semantics with a fixed header.
pub const DATA_TABLE_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_table",
    &[CustomPropSpec {
        name: ROW_HEIGHT_PROP,
        kind: ValueKind::Length,
        required: false,
    }],
)
.with_virtual_source_policy(VirtualSourcePolicy::SlotThenRows {
    slot: "row",
    rows: "rows",
})
.with_adapters(table_adapters)
.with_projected_contract("fret-table", 1);

fn table_adapters() -> Vec<AdapterDescriptor> {
    vec![AdapterDescriptor {
        id: "data-table".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Bounded,
        capacity: 128,
        dimensions: 1,
        row_type: Some("Any".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: fret_base::VIRTUAL_ROW_RESET.id.into(),
        lease: "fret-table.rows".into(),
    }]
}

/// Dispatch the same delta to every kit that owns nodes in this tree.
#[derive(Debug, Default)]
pub struct Tables {
    tables: HashMap<NodeId, MountedTable>,
}

impl Tables {
    /// Applies `MountedBlueprint::take_delta` after a mount, flush, or hot reload.
    /// Pass `None` for `mounted` with the final delta returned by `unmount`.
    /// `on_remove` receives each removed cell and row before deletion if it is still in the tree.
    pub fn apply_delta(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: Option<&MountedBlueprint>,
        delta: &MountDelta,
        mut on_remove: impl FnMut(&UiTree, NodeId),
    ) {
        for &id in &delta.removed {
            self.remove(tree, id, false, &mut on_remove);
        }
        let mut reset = Vec::new();
        for &id in &delta.sessions_reset {
            if let Some(table) = self.tables.get_mut(&id) {
                table.focus.clear();
                table.focus_ready.clear();
                table.typeahead.clear();
                table.cancel_pointer_gesture(tree);
                table.last_resize_click = None;
                table.auto_fit = None;
                table.resident_measurements = None;
                table.table.rebuild_axis |= table.table.row_measurements.invalidate_content();
                table.table.geometry_changed(true);
                let divider = table
                    .rollback_resize()
                    .filter(|(resize, _)| resize.captured(tree));
                reset.extend(divider.map(|(resize, _)| resize.divider));
                reset.extend(table.rows.nodes().chain(table.cells.nodes()));
            }
        }
        tree.reset_interactive_subtrees(reset);
        let Some(mounted) = mounted else { return };
        for (&id, refresh) in delta
            .spawned
            .iter()
            .map(|id| (id, false))
            .chain(delta.props_changed.iter().map(|id| (id, true)))
        {
            if mounted.tag(id) != Some(DATA_TABLE_TAG.tag) || tree.kind(id).is_none() {
                let keep_role = self.tables.contains_key(&id)
                    && mounted.active_prop(store, id, "role").is_some_and(|value| {
                        value.as_str().and_then(SemanticsRole::from_name)
                            == Some(SemanticsRole::Table)
                    });
                self.remove(tree, id, keep_role, &mut on_remove);
                continue;
            }
            let state = self
                .tables
                .entry(id)
                .or_insert_with(|| MountedTable::new(id));
            state.sync_direction(tree);
            if refresh {
                state.table.refresh_bindings();
            }
            state.publish_collection_semantics(tree, None);
            let height = mounted
                .active_prop(store, id, ROW_HEIGHT_PROP)
                .and_then(|value| value.length());
            let height = match height {
                Some(Length::Px(px)) if px.is_finite() && px > 0.0 => px,
                _ => DEFAULT_ROW_HEIGHT,
            };
            if state.authored_row_height != height {
                state.authored_row_height = height;
                state.table.set_row_height(height);
            }
        }
        for &id in delta.spawned.iter().chain(&delta.props_changed) {
            if !has_role(tree, id, SemanticsRole::ColumnHeader) {
                continue;
            }
            let Some(root) = successors(tree.parent(id), |&node| tree.parent(node))
                .find(|&node| has_role(tree, node, SemanticsRole::Table))
            else {
                continue;
            };
            let viewport = std::iter::once(&root)
                .chain(tree.children(root))
                .find(|node| self.tables.contains_key(node));
            if let Some(table) = viewport.and_then(|node| self.tables.get_mut(node)) {
                if let Some(key) = mounted
                    .active_prop(store, id, "item_key")
                    .as_ref()
                    .and_then(fret_base::RowKey::from_value)
                {
                    table.header_keys.insert(id, key.focus_key());
                } else {
                    table.header_keys.remove(&id);
                }
            }
        }
    }

    pub fn get(&self, id: NodeId) -> Option<&MountedTable> {
        self.tables.get(&id)
    }

    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut MountedTable> {
        self.tables.get_mut(&id)
    }

    fn remove(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        keep_role: bool,
        on_remove: &mut impl FnMut(&UiTree, NodeId),
    ) {
        if let Some(mut table) = self.tables.remove(&root) {
            table.release_resize(tree);
            table.cancel_pointer_gesture(tree);
            table.clear_nodes(tree, |tree, change| {
                if let TableNodeChange::Cell(PoolChange::Remove { node, .. })
                | TableNodeChange::Row(PoolChange::Remove { node, .. }) = change
                {
                    on_remove(tree, node);
                }
            });
            table.clear_collection_semantics(tree, keep_role);
            if table.disabled_core_anchor
                && let Ok(mut node) = tree.node_mut(root)
            {
                let _ = node.edit_style(|style| style.overflow_anchor = OverflowAnchor::Auto);
            }
        }
    }
}

/// The skin can replace node content and subscriptions when a key changes.
#[derive(Debug)]
pub enum TableNodeChange<'a> {
    Row(PoolChange<'a, TableRowKey>),
    Cell(PoolChange<'a, CellKey>),
}

#[derive(Clone, Copy)]
struct TableInteraction<'a> {
    tree: &'a UiTree,
    root: NodeId,
    surface: NodeId,
    seat: SeatId,
}

impl TableInteraction<'_> {
    fn allows<K: Eq + Hash>(
        self,
        pool: &NodePool<K>,
        disabled: &HashSet<K>,
        key: &K,
        intent: Interaction,
    ) -> bool {
        let node = match pool.slot_token(key).map(NodeSlotToken::occupant) {
            Some(occupant)
                if occupant.is_live_in(self.tree)
                    && within(self.tree, occupant.node, self.root) =>
            {
                occupant.node
            }
            Some(_) => return false,
            None => {
                if disabled.contains(key) {
                    return false;
                }
                self.root
            }
        };
        self.tree
            .can_interact_for_seat(self.surface, self.seat, node, intent)
    }
}

#[derive(Debug)]
struct Resize {
    device: InputDeviceId,
    pointer: PointerId,
    seat: SeatStamp,
    divider: NodeId,
    column: ColumnKey,
    column_revision: TransactionId,
    x: f32,
    width: f32,
    direction: f64,
    occupant: OccupantId,
    pin: ColumnPin,
    point: [f32; 2],
    dragged: bool,
    double_click: bool,
}

#[derive(Debug)]
struct ResizeClick {
    device: InputDeviceId,
    pointer: PointerId,
    occupant: OccupantId,
    column: ColumnKey,
    point: [f32; 2],
    at: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FocusTarget {
    Row(TableRowKey),
    Cell(CellKey),
}

impl FocusTarget {
    fn row(&self) -> TableRowKey {
        match self {
            Self::Row(key) => key.clone(),
            Self::Cell(key) => TableRowKey::Data(key.row.clone()),
        }
    }

    fn occupant(
        &self,
        rows: &NodePool<TableRowKey>,
        cells: &NodePool<CellKey>,
    ) -> Option<OccupantId> {
        match self {
            Self::Row(key) => rows.slot_token(key),
            Self::Cell(key) => cells.slot_token(key),
        }
        .map(NodeSlotToken::occupant)
    }
}

#[derive(Debug)]
struct FocusRequest {
    target: FocusTarget,
    reveal: bool,
    owner_revision: u64,
}

#[derive(Debug)]
struct ReadyFocus {
    sequence: u64,
    occupant: OccupantId,
    wait_for_layout: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct RevealViewport {
    scroll: [f64; 2],
    size: [f64; 2],
    sticky_groups: bool,
}

impl From<&TableWindow> for RevealViewport {
    fn from(window: &TableWindow) -> Self {
        Self {
            scroll: window.scroll,
            size: window.viewport,
            sticky_groups: window.sticky_groups,
        }
    }
}

type SlotTargets<K> = HashMap<NodeId, (K, OccupantId)>;

impl Resize {
    fn column_is_current(&self, table: &Table) -> bool {
        table.columns.revision(&self.column) == Some(self.column_revision)
    }

    fn capture(&self) -> PointerCapture {
        edit_capture(self.pointer, self.divider)
    }

    fn captured(&self, tree: &UiTree) -> bool {
        self.occupant.is_live_in(tree)
            && tree.pointer_capture_for_device(self.device, self.pointer) == Some(self.capture())
    }

    fn release(&self, tree: &mut UiTree) {
        if self.captured(tree) {
            let _ =
                tree.release_pointer_capture_for_device(self.device, self.pointer, self.divider);
        }
    }

    fn update(&mut self, tree: &UiTree, table: &mut Table, root: NodeId, point: [f32; 2]) {
        self.dragged |= beyond_slop(tree, self.pointer, self.point, point);
        if self.dragged
            && let Some([x, _]) = tree.layout_point(root, point)
        {
            self.apply(table, x);
        }
    }

    fn apply(&self, table: &mut Table, x: f32) {
        let size = f64::from(self.width) + (f64::from(x) - f64::from(self.x)) * self.direction;
        table.resize_column(&self.column, size);
    }
}

#[derive(Debug)]
struct HeaderTarget {
    column: ColumnKey,
    restore_hit: bool,
}

/// The table model, retained node slots, and active resize gesture for one custom tag.
#[derive(Debug)]
pub struct MountedTable {
    pub table: Table,
    root: NodeId,
    authored_row_height: f32,
    semantic_root: Option<NodeId>,
    defaulted_role: bool,
    header_height: Option<(NodeId, Option<AxisSizing>, AxisSizing)>,
    hidden_headers: Vec<NodeId>,
    /// Authored RowKeys encoded as column addresses, the same way as logical focus keys.
    header_keys: HashMap<NodeId, ColumnKey>,
    header_targets: HashMap<NodeId, HeaderTarget>,
    resize_targets: HashMap<NodeId, ColumnKey>,
    rows: NodePool<TableRowKey>,
    cells: NodePool<CellKey>,
    pending_cells: Vec<(CellKey, NodeId, Option<CellKey>)>,
    bands: [Option<NodeId>; 3],
    clips: HashMap<NodeId, [Option<NodeId>; 3]>,
    row_targets: SlotTargets<TableRowKey>,
    cell_targets: SlotTargets<CellKey>,
    disabled_rows: HashSet<TableRowKey>,
    disabled_cells: HashSet<CellKey>,
    disabled_binding_revision: u64,
    resident_measurements: Option<ResidentMeasurements>,
    disabled_core_anchor: bool,
    focus: VirtualFocus<FocusRequest>,
    focus_ready: HashMap<SeatId, ReadyFocus>,
    focus_revision: u64,
    managed_focus_mode: bool,
    typeahead: HashMap<SeatId, (SeatStamp, Typeahead)>,
    scroll_requests: Vec<(SeatId, u64)>,
    reveal_viewport: Option<RevealViewport>,
    resize: Option<Resize>,
    last_resize_click: Option<ResizeClick>,
    auto_fit: Option<AutoFitRequest>,
    gesture: Option<PointerGesture>,
    gesture_viewport: Option<MarqueeViewport>,
    gesture_columns: Vec<VisibleColumn>,
    drop_slot: Option<ColumnDropSlot>,
    drop_indicator: Option<NodeId>,
    column_order_change: Option<ColumnOrderChange>,
}

impl MountedTable {
    fn new(root: NodeId) -> Self {
        let table = Table::default();
        let disabled_binding_revision = table.binding_revision;
        Self {
            table,
            root,
            authored_row_height: DEFAULT_ROW_HEIGHT,
            semantic_root: None,
            defaulted_role: false,
            header_height: None,
            hidden_headers: Vec::new(),
            header_keys: HashMap::new(),
            header_targets: HashMap::new(),
            resize_targets: HashMap::new(),
            rows: NodePool::default(),
            cells: NodePool::default(),
            pending_cells: Vec::new(),
            bands: [None; 3],
            clips: HashMap::new(),
            row_targets: HashMap::new(),
            cell_targets: HashMap::new(),
            disabled_rows: HashSet::new(),
            disabled_cells: HashSet::new(),
            disabled_binding_revision,
            resident_measurements: None,
            disabled_core_anchor: false,
            focus: VirtualFocus::default(),
            focus_ready: HashMap::new(),
            focus_revision: 0,
            managed_focus_mode: false,
            typeahead: HashMap::new(),
            scroll_requests: Vec::new(),
            reveal_viewport: None,
            resize: None,
            last_resize_click: None,
            auto_fit: None,
            gesture: None,
            gesture_viewport: None,
            gesture_columns: Vec::new(),
            drop_slot: None,
            drop_indicator: None,
            column_order_change: None,
        }
    }

    pub fn row_node(&self, key: &TableRowKey) -> Option<NodeId> {
        self.rows.get(key)
    }

    pub fn cell_node(&self, key: &CellKey) -> Option<NodeId> {
        self.cells.get(key)
    }

    /// Plans the next window using settled resident heights. A live navigation reveal
    /// takes precedence over reading-anchor compensation. Feed `TableWindow::scroll`
    /// back to the table's scroll owner and reconcile the returned window.
    pub fn window(&mut self, tree: &UiTree, request: WindowRequest<'_>) -> TableWindow {
        let explicit = self
            .table
            .row_reading
            .as_ref()
            .is_some_and(|reading| !reading.matches_scroll(finite(request.scroll[1])));
        self.plan_window(tree, request, explicit)
    }

    /// Plans an explicit scroll, including a user gesture that resolves to the previous
    /// offset. The user scroll supersedes any pending reveal and reading-anchor compensation.
    pub fn window_at(&mut self, tree: &UiTree, request: WindowRequest<'_>) -> TableWindow {
        self.plan_window(tree, request, true)
    }

    fn plan_window(
        &mut self,
        tree: &UiTree,
        request: WindowRequest<'_>,
        explicit: bool,
    ) -> TableWindow {
        self.sync_direction(tree);
        let size = request.viewport.map(|size| finite(size).max(0.0));
        self.table.update_measurement_width(size[0]);
        self.measure_resident_rows(tree);
        if explicit {
            self.focus.retain(|request| !request.key.reveal);
            self.validate_focus_requests(tree);
            return self.table.window_at(request);
        }
        let viewport = RevealViewport {
            scroll: request.scroll.map(finite),
            size,
            sticky_groups: request.sticky_groups,
        };
        if let Some(scroll) = self.take_scroll_offsets(Some(tree), Some(viewport)) {
            let mut window = self.table.window_at(WindowRequest { scroll, ..request });
            window.scroll_delta =
                std::array::from_fn(|axis| window.scroll[axis] - viewport.scroll[axis]);
            window
        } else {
            self.table.window(request)
        }
    }

    fn sync_direction(&mut self, tree: &UiTree) {
        let direction = tree.resolved_layout_direction(self.root);
        if self.table.direction != direction {
            self.table.direction = direction;
            self.table.geometry_changed(true);
        }
    }

    /// Captures the current row binding for work deferred past reconciliation.
    pub fn row_slot_token(&self, key: &TableRowKey) -> Option<NodeSlotToken> {
        self.rows.slot_token(key)
    }

    /// Returns the row if the captured binding still occupies its slot in this tree.
    pub fn resolve_row_slot(
        &self,
        tree: &UiTree,
        key: &TableRowKey,
        token: NodeSlotToken,
    ) -> Option<NodeId> {
        self.rows
            .resolve_slot(tree, key, token)
            .filter(|&node| within(tree, node, self.root))
    }

    /// Applies a body row's selection gesture using the slot captured at activation time.
    pub fn select_row_slot(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        token: NodeSlotToken,
        modifiers: Modifiers,
    ) -> bool {
        let Some(key @ TableRowKey::Data(row)) =
            slot_target(&self.row_targets, tree, token.occupant().node)
        else {
            return false;
        };
        if self.resolve_row_slot(tree, key, token).is_none() {
            return false;
        }
        let row = row.clone();
        let access = self.interaction(tree, surface, seat);
        self.select_row_for_seat(
            access,
            &row,
            selection_op(
                modifiers.shift,
                tree.shortcut_platform().is_primary(modifiers),
            ),
        )
    }

    /// Reconciles absolute, clipped row and cell slots. The callback binds content and subscriptions.
    /// Recycled cells move to their new row before they receive a bind notification.
    pub fn reconcile_nodes(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        mut change: impl FnMut(&mut UiTree, TableNodeChange<'_>),
    ) -> Result<(), TreeError> {
        let root = self.root;
        let style = tree.style(root).ok_or(TreeError::MissingNode)?;
        if style.overflow_anchor != OverflowAnchor::None {
            // The resolved table offset already positions every pooled row.
            tree.node_mut(root)?
                .edit_style(|style| style.overflow_anchor = OverflowAnchor::None)?;
            self.disabled_core_anchor = true;
        }
        self.sync_direction(tree);
        let direction = self.table.direction;
        let columns = if window.direction == direction {
            Cow::Borrowed(window.columns.as_slice())
        } else {
            let mut columns = window.columns.clone();
            for column in &mut columns {
                column.x = column_x(window, column, direction);
            }
            Cow::Owned(columns)
        };
        self.resident_measurements = None;
        self.validate_focus_requests(tree);
        let existing_focus: Vec<_> = self
            .focus
            .iter()
            .filter_map(|request| {
                Some((
                    request.seat,
                    request.key.target.occupant(&self.rows, &self.cells)?,
                ))
            })
            .collect();
        self.park_recycled_focus(tree, window);
        let pins = self.editing_pins(tree, window, &columns);
        let slots = ResidentSlots::new(window, &columns, pins);
        let [width, height] = window.viewport;
        let sticky_row = slots.rows.iter().find(|row| row.sticky);
        let header = window.sticky_inset;
        let body = clip_node(
            tree,
            root,
            &mut self.bands[0],
            [0.0, header, width, height - header],
            0,
        )?;
        let sticky = clip_node(tree, root, &mut self.bands[1], [0.0, 0.0, width, header], 1)?;
        let body_after = if sticky_row.is_some() {
            clip_node(
                tree,
                root,
                &mut self.bands[2],
                [0.0, header, width, height - header],
                0,
            )?
        } else {
            body
        };
        let row_bands: HashMap<_, _> = slots
            .rows
            .iter()
            .map(|row| {
                let parent = if row.sticky {
                    sticky
                } else if sticky_row.is_some_and(|sticky| row.index > sticky.index) {
                    body_after
                } else {
                    body
                };
                (&row.row.key, parent)
            })
            .collect();
        let mut error = None;
        let cells = slots.rows.iter().flat_map(|row| {
            slots.columns(row).map(move |(key, column)| CellKey {
                row: key.clone(),
                column: column.key.clone(),
            })
        });
        let revision = self.table.binding_revision;
        if self.disabled_binding_revision == revision {
            self.snapshot_disabled_slots(tree);
        } else {
            self.disabled_rows.clear();
            self.disabled_cells.clear();
            self.disabled_binding_revision = revision;
        }
        let pending = &mut self.pending_cells;
        pending.clear();
        self.cells
            .reconcile_revision(tree, cells, revision, |tree, event| match event {
                PoolChange::Bind {
                    key,
                    node,
                    previous,
                } => {
                    if previous.is_some_and(|previous| previous != key)
                        && let Err(err) = tree.detach_subtree(node)
                    {
                        error = Some(err);
                    }
                    pending.push((key.clone(), node, previous.cloned()));
                }
                PoolChange::Remove { .. } => change(tree, TableNodeChange::Cell(event)),
            });
        if error.is_none() {
            self.rows.reconcile_revision(
                tree,
                slots.rows.iter().map(|row| row.row.key.clone()),
                revision,
                |tree, event| {
                    if let PoolChange::Bind {
                        key,
                        node,
                        previous,
                    } = event
                    {
                        if let Some(&parent) = row_bands.get(key)
                            && let Err(err) = attach(tree, parent, node)
                        {
                            error = Some(err);
                        }
                        if let Some(previous) = previous
                            && previous != key
                            && let Some(mut sem) = tree.authored_semantics(node).cloned()
                            && sem.label.as_deref() == Some(row_name(previous))
                        {
                            sem.label = None;
                            tree.node_mut(node)
                                .and_then(|mut node| node.set_semantics(Some(sem)))
                                .unwrap_or_default();
                        }
                    }
                    change(tree, TableNodeChange::Row(event));
                },
            );
        }
        if error.is_none() {
            error = self.position_nodes(tree, &slots, &row_bands, header).err();
        }
        let pending = &mut self.pending_cells;
        if error.is_none() {
            // Row callbacks can start an edit on a detached cell before its new binding arrives.
            tree.reset_interactive_subtrees(pending.iter().filter_map(|(key, node, previous)| {
                previous
                    .as_ref()
                    .is_some_and(|previous| previous != key)
                    .then_some(*node)
            }));
            for (key, node, previous) in pending.drain(..) {
                change(
                    tree,
                    TableNodeChange::Cell(PoolChange::Bind {
                        key: &key,
                        node,
                        previous: previous.as_ref(),
                    }),
                );
            }
        }
        pending.clear();
        if let Some(error) = error {
            self.clear_nodes(tree, change);
            return Err(error);
        }
        self.publish_collection_semantics(tree, Some(window));
        let header_count = self.publish_header_semantics(tree, window, &columns)?;
        self.refresh_gesture_window(tree, window, &columns);
        self.row_targets.clear();
        self.cell_targets.clear();
        for row in slots.rows.iter() {
            if let Some(node) = self.rows.set_item_semantics(
                tree,
                &row.row.key,
                SemanticsRole::Row,
                Some((row.index + header_count, window.row_count + header_count)),
                Some(window.column_count),
            ) {
                if let Some(token) = self.rows.slot_token(&row.row.key) {
                    self.row_targets
                        .insert(node, (row.row.key.clone(), token.occupant()));
                }
                let mut sem = tree.authored_semantics(node).cloned().unwrap_or_default();
                sem.actions.set(
                    SemanticsActions::EXPAND,
                    row.row.has_children && !row.row.expanded,
                );
                sem.actions
                    .set(SemanticsActions::COLLAPSE, row.row.expanded);
                sem.flags.set(SemanticsFlags::EXPANDED, row.row.expanded);
                sem.flags.set(
                    SemanticsFlags::COLLAPSED,
                    row.row.has_children && !row.row.expanded,
                );
                sem.label
                    .get_or_insert_with(|| row_name(&row.row.key).into());
                if let TableRowKey::Data(key) = &row.row.key {
                    sem.actions.insert(SemanticsActions::ACTIVATE);
                    let selected = self.table.row_selection().contains(key);
                    sem.flags.set(SemanticsFlags::SELECTED, selected);
                    tree.set_pseudo_state(node, PseudoState::SELECTED, selected);
                } else {
                    sem.actions.remove(SemanticsActions::ACTIVATE);
                    sem.flags.remove(SemanticsFlags::SELECTED);
                    tree.set_pseudo_state(node, PseudoState::SELECTED, false);
                }
                tree.node_mut(node)?.set_semantics(Some(sem))?;
                let style = tree.style(node).ok_or(TreeError::MissingNode)?;
                if style.focus_mode == fret_core::FocusMode::None {
                    tree.node_mut(node)?.set_style(
                        style.with(|style| style.focus_mode = fret_core::FocusMode::All),
                    )?;
                }
            }
            for (key, column) in slots.columns(row) {
                let key = CellKey {
                    row: key.clone(),
                    column: column.key.clone(),
                };
                if let Some(node) = self.cells.set_item_semantics(
                    tree,
                    &key,
                    SemanticsRole::Cell,
                    Some((column.index, window.column_count)),
                    None,
                ) {
                    let selected = self.table.selected_cells.contains(&key);
                    tree.set_pseudo_state(node, PseudoState::SELECTED, selected);
                    let mut sem = tree.authored_semantics(node).cloned().unwrap_or_default();
                    sem.flags.set(SemanticsFlags::SELECTED, selected);
                    sem.actions.insert(SemanticsActions::ACTIVATE);
                    tree.node_mut(node)?.set_semantics(Some(sem))?;
                    if tree.focus_mode(node) == fret_core::FocusMode::None {
                        tree.set_control_focus_mode(
                            node,
                            Some(fret_core::FocusMode::Accessibility),
                        );
                    }
                    if let Some(token) = self.cells.slot_token(&key) {
                        self.cell_targets.insert(node, (key, token.occupant()));
                    }
                }
            }
        }
        self.snapshot_disabled_slots(tree);
        self.stage_focus(tree, window, &existing_focus);
        self.commit_ready_focus(tree, false);
        self.resident_measurements = ResidentMeasurements::for_window(window);
        Ok(())
    }

    fn snapshot_disabled_slots(&mut self, tree: &UiTree) {
        let root_disabled = tree
            .semantic_flags(self.root)
            .contains(SemanticsFlags::DISABLED);
        if !root_disabled {
            for (&node, (key, occupant)) in &self.row_targets {
                if !occupant.is_live_in(tree) || !within(tree, node, self.root) {
                    continue;
                }
                if tree.semantic_flags(node).contains(SemanticsFlags::DISABLED) {
                    self.disabled_rows.insert(key.clone());
                } else {
                    self.disabled_rows.remove(key);
                }
            }
            for (&node, (key, occupant)) in &self.cell_targets {
                if !occupant.is_live_in(tree) || !within(tree, node, self.root) {
                    continue;
                }
                let row_disabled = self
                    .disabled_rows
                    .contains(&TableRowKey::Data(key.row.clone()));
                if !row_disabled {
                    if tree.semantic_flags(node).contains(SemanticsFlags::DISABLED) {
                        self.disabled_cells.insert(key.clone());
                    } else {
                        self.disabled_cells.remove(key);
                    }
                }
            }
        }
        self.disabled_rows.retain(|key| match key {
            TableRowKey::Data(key) => self.table.raw.get(key).is_some(),
            TableRowKey::Group { column, .. } => self.table.group_by.as_ref() == Some(column),
        });
        self.disabled_cells.retain(|key| {
            self.table.raw.get(&key.row).is_some() && self.table.columns.get(&key.column).is_some()
        });
    }

    /// Reveals a projected row. Take the offset with [`Self::take_scroll_request_in`],
    /// reconcile, run layout, and call [`Self::settle_focus`]. Report external focus
    /// and surface transitions while the request is pending.
    pub fn focus_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        key: TableRowKey,
        window: &TableWindow,
    ) -> bool {
        self.validate_focus_requests(tree);
        self.focus.cancel(seat);
        self.focus_ready.remove(&seat);
        if self.table.order.index(&key).is_none() {
            return false;
        }
        if !self.row_eligible(tree, surface, seat, &key, Interaction::Activate) {
            return false;
        }
        self.request_focus(tree, surface, seat, FocusTarget::Row(key), true, window)
    }

    fn request_focus(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        target: FocusTarget,
        reveal: bool,
        window: &TableWindow,
    ) -> bool {
        if tree.focus_mode(self.root) == fret_core::FocusMode::None {
            tree.set_control_focus_mode(self.root, Some(fret_core::FocusMode::Accessibility));
            self.managed_focus_mode = true;
        }
        if !tree.window_has_focus(surface)
            || !tree.can_interact_for_seat(surface, seat, self.root, Interaction::Activate)
        {
            return false;
        }
        if (tree.focused_for_seat(seat) != Some(self.root)
            || tree.focus_surface(seat) != Some(surface))
            && !tree.set_focus_for_seat(surface, seat, self.root)
        {
            return false;
        }
        if !self.focus.request(
            tree,
            surface,
            self.root,
            seat,
            FocusRequest {
                target,
                reveal,
                owner_revision: tree.focus_revision_for_seat(seat),
            },
        ) {
            return false;
        }
        self.focus_ready.remove(&seat);
        self.reveal_viewport = Some(window.into());
        self.refresh_scroll_requests();
        self.publish_active_descendant(tree);
        true
    }

    fn park_recycled_focus(&mut self, tree: &mut UiTree, window: &TableWindow) {
        let leaving: Vec<_> = tree
            .focused_seats()
            .filter(|&(_, node)| !tree.is_text_editing(node))
            .filter_map(|(seat, node)| {
                if node == self.root {
                    return None;
                }
                let target = self.focused_item(tree, seat)?;
                if let FocusTarget::Cell(key) = &target
                    && self.table.columns.rank(&key.column).is_none()
                {
                    return None;
                }
                self.table.order.index(&target.row())?;
                self.focus_rect(window, &target).is_none().then_some((
                    seat,
                    target,
                    tree.focus_surface(seat)?,
                ))
            })
            .collect();
        for (seat, target, surface) in leaving {
            self.request_focus(tree, surface, seat, target, false, window);
        }
    }

    fn validate_focus_model(&mut self) {
        self.table.prepare_rows();
        if self.focus_revision != self.table.focus_revision {
            self.focus.clear();
            self.typeahead.clear();
            self.focus_revision = self.table.focus_revision;
        }
        self.focus.retain(|request| {
            self.table.order.index(&request.key.target.row()).is_some()
                && match &request.key.target {
                    FocusTarget::Row(_) => true,
                    FocusTarget::Cell(key) => self.table.columns.rank(&key.column).is_some(),
                }
        });
    }

    fn validate_focus_requests(&mut self, tree: &UiTree) {
        self.validate_focus_model();
        let root = self.root;
        self.focus.retain(|request| {
            if request.key.owner_revision != tree.focus_revision_for_seat(request.seat)
                || !request.is_current(tree, root)
            {
                return false;
            }
            let access = TableInteraction {
                tree,
                root,
                surface: request.surface,
                seat: request.seat,
            };
            match &request.key.target {
                FocusTarget::Row(key) => {
                    access.allows(&self.rows, &self.disabled_rows, key, Interaction::Activate)
                }
                FocusTarget::Cell(key) => {
                    access.allows(
                        &self.rows,
                        &self.disabled_rows,
                        &TableRowKey::Data(key.row.clone()),
                        Interaction::Activate,
                    ) && access.allows(
                        &self.cells,
                        &self.disabled_cells,
                        key,
                        Interaction::Activate,
                    )
                }
            }
        });
        self.focus_ready
            .retain(|seat, _| self.focus.get(*seat).is_some());
        self.retain_scroll_requests();
    }

    fn retain_scroll_requests(&mut self) {
        self.scroll_requests.retain(|(seat, sequence)| {
            self.focus
                .get(*seat)
                .is_some_and(|request| request.sequence == *sequence)
        });
    }

    fn refresh_scroll_requests(&mut self) {
        self.scroll_requests.clear();
        self.scroll_requests.extend(
            self.focus
                .iter()
                .filter(|request| {
                    request.key.reveal && !self.focus_ready.contains_key(&request.seat)
                })
                .map(|request| (request.seat, request.sequence)),
        );
    }

    fn stage_focus(
        &mut self,
        tree: &UiTree,
        window: &TableWindow,
        existing: &[(SeatId, OccupantId)],
    ) {
        self.focus_ready.clear();
        for request in self.focus.iter() {
            let target = &request.key.target;
            let (Some([x, y, width, height]), Some(occupant)) = (
                self.focus_rect(window, target),
                target.occupant(&self.rows, &self.cells),
            ) else {
                continue;
            };
            let node = occupant.node;
            let already_laid_out = existing.contains(&(request.seat, occupant))
                && tree.settled_layout_revision() != 0
                && tree
                    .bounds(self.root)
                    .zip(tree.bounds(node))
                    .is_some_and(|(root, bounds)| {
                        [
                            bounds.x - root.x,
                            bounds.y - root.y,
                            bounds.width,
                            bounds.height,
                        ]
                        .into_iter()
                        .map(f64::from)
                        .zip([x, y, width, height])
                        .all(|(actual, planned)| (actual - planned).abs() < 0.01)
                    })
                && laid_out_clips_allow_focus(tree, self.root, node);
            self.focus_ready.insert(
                request.seat,
                ReadyFocus {
                    sequence: request.sequence,
                    occupant,
                    wait_for_layout: (!already_laid_out).then(|| tree.settled_layout_revision()),
                },
            );
        }
        self.reveal_viewport = Some(window.into());
        self.refresh_scroll_requests();
    }

    fn focus_rect(&self, window: &TableWindow, target: &FocusTarget) -> Option<[f64; 4]> {
        let key = target.row();
        let index = self.table.order.index(&key)?;
        let slot = window
            .rows
            .binary_search_by_key(&index, |row| row.index)
            .ok()?;
        let row = &window.rows[slot];
        let clip = if row.sticky {
            0.0..window.sticky_inset
        } else {
            window.sticky_inset..window.viewport[1]
        };
        if !row.visible || row.row.key != key || !band_fits_clip(row.y, row.height, clip) {
            return None;
        }
        let (x, width) = match target {
            FocusTarget::Row(_) => (0.0, window.viewport[0]),
            FocusTarget::Cell(key) => {
                let rank = self.table.columns.rank(&key.column)?;
                let slot = window
                    .columns
                    .binary_search_by_key(&rank, |column| column.index)
                    .ok()?;
                let column = &window.columns[slot];
                let x = column_x(window, column, self.table.direction);
                if !column.visible
                    || column.key != key.column
                    || !band_fits_clip(x, column.width, window.column_clip(column.pin))
                {
                    return None;
                }
                (x, column.width)
            }
        };
        Some([x, row.y, width, row.height])
    }

    /// Commits the staged slot after the host has laid out its surface.
    pub fn settle_focus(&mut self, tree: &mut UiTree) {
        self.commit_ready_focus(tree, true);
    }

    fn commit_ready_focus(&mut self, tree: &mut UiTree, layout_completed: bool) {
        self.validate_focus_requests(tree);
        self.focus.retain(|request| {
            let Some(ready) = self.focus_ready.get(&request.seat) else {
                return true;
            };
            if !layout_completed && ready.wait_for_layout == Some(tree.settled_layout_revision()) {
                return true;
            }
            if ready.sequence != request.sequence
                || request.key.target.occupant(&self.rows, &self.cells) != Some(ready.occupant)
            {
                return false;
            }
            let Some(node) = request
                .resolve_occupant(tree, ready.occupant)
                .filter(|&node| within(tree, node, self.root))
            else {
                return false;
            };
            if !laid_out_clips_allow_focus(tree, self.root, node) {
                return true;
            }
            if !tree.navigate_focus_for_seat(request.surface, request.seat, node) {
                let _ = tree.set_focus_for_seat(request.surface, request.seat, node);
            }
            false
        });
        self.focus_ready
            .retain(|seat, _| self.focus.get(*seat).is_some());
        self.retain_scroll_requests();
        self.publish_active_descendant(tree);
    }

    fn publish_active_descendant(&self, tree: &mut UiTree) {
        let Some(root) = self.semantic_root else {
            return;
        };
        let active = tree.focused().filter(|node| {
            within(tree, *node, self.root)
                && (slot_target(&self.row_targets, tree, *node).is_some()
                    || slot_target(&self.cell_targets, tree, *node).is_some())
                && tree.focus_surface(SeatId::PRIMARY).is_some_and(|surface| {
                    tree.can_interact_in(surface, *node, Interaction::Activate)
                })
        });
        if let Some(mut sem) = tree.authored_semantics(root).cloned()
            && sem.active_descendant != active
        {
            sem.active_descendant = active;
            tree.node_mut(root)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
    }

    fn row_eligible(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        key: &TableRowKey,
        intent: Interaction,
    ) -> bool {
        self.interaction(tree, surface, seat)
            .allows(&self.rows, &self.disabled_rows, key, intent)
    }

    fn interaction<'a>(
        &self,
        tree: &'a UiTree,
        surface: NodeId,
        seat: SeatId,
    ) -> TableInteraction<'a> {
        TableInteraction {
            tree,
            root: self.root,
            surface,
            seat,
        }
    }

    fn select_row_for_seat(
        &mut self,
        access: TableInteraction<'_>,
        key: &RowKey,
        op: SelectionOp,
    ) -> bool {
        let (pool, disabled) = (&self.rows, &self.disabled_rows);
        self.table
            .select_projected_row(access.seat, key, op, |key| {
                access.allows(
                    pool,
                    disabled,
                    &TableRowKey::Data(key.clone()),
                    Interaction::Activate,
                )
            })
    }

    fn select_cell_for_seat(
        &mut self,
        access: TableInteraction<'_>,
        key: &CellKey,
        op: SelectionOp,
    ) -> bool {
        let (rows, cells, disabled_rows, disabled_cells) = (
            &self.rows,
            &self.cells,
            &self.disabled_rows,
            &self.disabled_cells,
        );
        self.table
            .select_projected_cell(access.seat, key, op, |key| {
                access.allows(
                    rows,
                    disabled_rows,
                    &TableRowKey::Data(key.row.clone()),
                    Interaction::Activate,
                ) && access.allows(cells, disabled_cells, key, Interaction::Activate)
            })
    }

    fn focused_item(&self, tree: &UiTree, seat: SeatId) -> Option<FocusTarget> {
        let node = tree.focused_for_seat(seat)?;
        if node == self.root {
            self.focus
                .get(seat)
                .map(|request| request.key.target.clone())
        } else if !within(tree, node, self.root) {
            None
        } else if let Some(key) = slot_target(&self.cell_targets, tree, node) {
            Some(FocusTarget::Cell(key.clone()))
        } else {
            slot_target(&self.row_targets, tree, node)
                .cloned()
                .map(FocusTarget::Row)
        }
    }

    /// Run before core key dispatch for body navigation and selection.
    /// Alt+Up/Down and the gamepad shoulders move a row among its projected siblings.
    pub fn handle_row_key(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        event: &InputEvent,
    ) -> bool {
        self.handle_row_key_for_seat(
            tree,
            window,
            tree.seat_for_input(event, fret_core::InputDeviceId::DEFAULT),
            event,
        )
    }

    /// Routes a keyboard event for a caller-assigned seat. Navigation events carry their own seat.
    pub fn handle_row_key_for_seat(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        seat: SeatId,
        event: &InputEvent,
    ) -> bool {
        let seat = if matches!(
            event,
            InputEvent::KeyDown { .. } | InputEvent::TextCommit(_)
        ) {
            seat
        } else {
            tree.seat_for_input(event, fret_core::InputDeviceId::DEFAULT)
        };
        self.validate_focus_requests(tree);
        if tree
            .focused_for_seat(seat)
            .is_some_and(|node| tree.is_text_editing(node))
        {
            return false;
        }
        let (Some(surface), Some(target)) =
            (tree.focus_surface(seat), self.focused_item(tree, seat))
        else {
            return false;
        };
        let key = match target {
            FocusTarget::Row(key) => key,
            FocusTarget::Cell(key) => {
                return self.handle_cell_key(tree, window, event, surface, seat, key);
            }
        };
        if !tree.window_has_focus(surface)
            || !self.row_eligible(tree, surface, seat, &key, Interaction::Activate)
        {
            return false;
        }
        let Some(current) = self.table.order.index(&key) else {
            return false;
        };
        if let Some(text) = Typeahead::input_text(event, false)
            && let Some(owner) = tree.occupant_id(self.root)
        {
            let now = Duration::try_from_secs_f64(tree.input_time()).unwrap_or(Duration::MAX);
            let (stamp, matcher) = self.typeahead.entry(seat).or_default();
            let current_stamp = tree.seat_stamp(seat);
            if *stamp != current_stamp {
                matcher.clear();
                *stamp = current_stamp;
            }
            if matcher.push_for(tree, owner, now, text) {
                let table = &self.table;
                let slots = &self.rows;
                let disabled_rows = &self.disabled_rows;
                let rows = &table.order.rows;
                let access = TableInteraction {
                    tree,
                    root: self.root,
                    surface,
                    seat,
                };
                let next = matcher.find(rows.len(), Some(current), |index| {
                    let key = &rows[index].key;
                    access
                        .allows(slots, disabled_rows, key, Interaction::Activate)
                        .then(|| row_search_label(table, slots, tree, key))
                });
                if let Some(next) = next {
                    let key = rows[next].key.clone();
                    let _ = self.focus_item(tree, surface, seat, key, window);
                }
                return true;
            }
        }
        let (code, modifiers) = match event {
            InputEvent::KeyDown { stroke, .. } => {
                if stroke.primary_letter_for(tree.shortcut_platform(), b'a') {
                    let access = self.interaction(tree, surface, seat);
                    let (rows, disabled_rows) = (&self.rows, &self.disabled_rows);
                    return self.table.select_all_rows_for_seat(seat, |key| {
                        access.allows(
                            rows,
                            disabled_rows,
                            &TableRowKey::Data(key.clone()),
                            Interaction::Activate,
                        )
                    });
                }
                (stroke.key.clone(), stroke.modifiers)
            }
            InputEvent::Navigate { direction, .. } => {
                (KeyCode::Arrow(*direction), Modifiers::default())
            }
            InputEvent::Confirm { .. } => (KeyCode::Enter, Modifiers::default()),
            _ => return false,
        };
        let alt_only = modifiers.alt && !modifiers.ctrl && !modifiers.meta && !modifiers.shift;
        match code {
            KeyCode::Arrow(NavDirection::Up) if alt_only => {
                return self.reorder_focused_row(tree, window, seat, false);
            }
            KeyCode::Arrow(NavDirection::Down) if alt_only => {
                return self.reorder_focused_row(tree, window, seat, true);
            }
            KeyCode::GamepadL1 => return self.reorder_focused_row(tree, window, seat, false),
            KeyCode::GamepadR1 => return self.reorder_focused_row(tree, window, seat, true),
            _ => {}
        }
        let primary = tree.shortcut_platform().is_primary(modifiers);
        if modifiers.alt || modifiers.shortcut() && !primary {
            return false;
        }
        let last = self.table.order.rows.len() - 1;
        let (start, forward) = match code {
            KeyCode::Arrow(NavDirection::Up) => (current.saturating_sub(1), false),
            KeyCode::Arrow(NavDirection::Down) => ((current + 1).min(last), true),
            KeyCode::Home => (0, true),
            KeyCode::End => (last, false),
            KeyCode::PageUp | KeyCode::PageDown if !primary => {
                let forward = code == KeyCode::PageDown;
                let Some(next) =
                    self.table
                        .page_row(current, window.viewport[1] - window.sticky_inset, forward)
                else {
                    return false;
                };
                (next.min(last), forward)
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                return match key {
                    TableRowKey::Data(key) => self.select_row_for_seat(
                        self.interaction(tree, surface, seat),
                        &key,
                        selection_op(modifiers.shift, primary),
                    ),
                    TableRowKey::Group { .. } => {
                        let expanded = self.table.order.rows[current].expanded;
                        self.table.set_expanded(key, !expanded)
                    }
                };
            }
            _ => return false,
        };
        let access = self.interaction(tree, surface, seat);
        let direction = if forward {
            NavDirection::Down
        } else {
            NavDirection::Up
        };
        let rows = &self.table.order.rows;
        let candidates = if forward {
            &rows[start..]
        } else {
            &rows[..=start]
        };
        let Some(next) = navigate_indexed(
            candidates.iter().map(|row| &row.key),
            |key| access.allows(&self.rows, &self.disabled_rows, key, Interaction::Activate),
            direction,
        ) else {
            return true;
        };
        if let TableRowKey::Data(row) = &next
            && (!primary || modifiers.shift)
        {
            if modifiers.shift
                && let TableRowKey::Data(current) = &key
            {
                seed_anchor(&mut self.table.selected_rows, seat, current);
            }
            self.select_row_for_seat(access, row, selection_op(modifiers.shift, false));
        }
        self.focus_item(tree, surface, seat, next, window)
    }

    fn handle_cell_key(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        event: &InputEvent,
        surface: NodeId,
        seat: SeatId,
        mut key: CellKey,
    ) -> bool {
        let access = self.interaction(tree, surface, seat);
        if !tree.window_has_focus(surface)
            || !access.allows(
                &self.cells,
                &self.disabled_cells,
                &key,
                Interaction::Activate,
            )
            || !access.allows(
                &self.rows,
                &self.disabled_rows,
                &TableRowKey::Data(key.row.clone()),
                Interaction::Activate,
            )
        {
            return false;
        }
        let (direction, page, extend) = match event {
            InputEvent::KeyDown { stroke, .. } if !stroke.modifiers.shortcut() => {
                let (direction, page) = match stroke.key {
                    KeyCode::Arrow(direction) => (direction, false),
                    KeyCode::PageUp => (NavDirection::Up, true),
                    KeyCode::PageDown => (NavDirection::Down, true),
                    KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                        return self.select_cell_for_seat(
                            access,
                            &key,
                            selection_op(stroke.modifiers.shift, false),
                        );
                    }
                    _ => return false,
                };
                (direction, page, stroke.modifiers.shift)
            }
            InputEvent::Navigate { direction, .. } => (*direction, false, false),
            InputEvent::Confirm { .. } => {
                return self.select_cell_for_seat(access, &key, SelectionOp::Replace);
            }
            _ => return false,
        };
        if extend {
            seed_anchor(&mut self.table.selected_cells, seat, &key);
        }
        match direction {
            NavDirection::Left | NavDirection::Right => {
                let Some(rank) = self.table.columns.rank(&key.column) else {
                    return false;
                };
                let columns = &self.table.columns;
                let candidates = columns.navigation_candidates(
                    rank,
                    direction == NavDirection::Right,
                    tree.resolved_layout_direction(self.root),
                );
                let Some(column) = navigate_indexed(
                    candidates,
                    |column| {
                        columns.can_reveal(column, window.viewport[0])
                            && access.allows(
                                &self.cells,
                                &self.disabled_cells,
                                &CellKey {
                                    row: key.row.clone(),
                                    column: column.clone(),
                                },
                                Interaction::Activate,
                            )
                    },
                    direction,
                ) else {
                    return true;
                };
                key.column = column;
            }
            NavDirection::Up | NavDirection::Down => {
                let Some(&(projected_index, data_index)) = self.table.order.positions.get(&key.row)
                else {
                    return false;
                };
                let forward = direction == NavDirection::Down;
                let eligible = |row: &RowKey| {
                    access.allows(
                        &self.rows,
                        &self.disabled_rows,
                        &TableRowKey::Data(row.clone()),
                        Interaction::Activate,
                    ) && access.allows(
                        &self.cells,
                        &self.disabled_cells,
                        &CellKey {
                            row: row.clone(),
                            column: key.column.clone(),
                        },
                        Interaction::Activate,
                    )
                };
                let next = if page {
                    let Some(next) = self.table.page_row(
                        projected_index,
                        window.viewport[1] - window.sticky_inset,
                        forward,
                    ) else {
                        return false;
                    };
                    let rows = &self.table.order.rows;
                    let Some(last) = rows.len().checked_sub(1) else {
                        return false;
                    };
                    let next = next.min(last);
                    let candidates = if forward {
                        &rows[next..]
                    } else {
                        &rows[..=next]
                    };
                    navigate_indexed(
                        candidates.iter().filter_map(|row| match &row.key {
                            TableRowKey::Data(key) => Some(key),
                            TableRowKey::Group { .. } => None,
                        }),
                        eligible,
                        direction,
                    )
                } else {
                    let rows = &self.table.order.selectable;
                    let candidates = if forward {
                        &rows[data_index + 1..]
                    } else {
                        &rows[..data_index]
                    };
                    navigate_indexed(candidates.iter(), eligible, direction)
                };
                if let Some(row) = next {
                    key.row = row;
                } else if page {
                    return true;
                }
            }
            _ => return false,
        }
        if !self
            .table
            .columns
            .can_reveal(&key.column, window.viewport[0])
            || !access.allows(
                &self.cells,
                &self.disabled_cells,
                &key,
                Interaction::Activate,
            )
        {
            return true;
        }
        if extend {
            self.select_cell_for_seat(access, &key, SelectionOp::Extend);
        }
        self.request_focus(tree, surface, seat, FocusTarget::Cell(key), true, window)
    }

    /// Moves the focused row in source order, validating both endpoints like a pointer drop.
    pub fn reorder_focused_row(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        seat: SeatId,
        forward: bool,
    ) -> bool {
        self.validate_focus_requests(tree);
        let (Some(surface), Some(FocusTarget::Row(TableRowKey::Data(source)))) =
            (tree.focus_surface(seat), self.focused_item(tree, seat))
        else {
            return false;
        };
        let key = TableRowKey::Data(source.clone());
        let Some(index) = self.table.order.index(&key) else {
            return false;
        };
        if !self.row_eligible(tree, surface, seat, &key, Interaction::Edit)
            || !self.table.sort.is_empty()
        {
            return false;
        }
        let zone = if forward {
            DropZone::After
        } else {
            DropZone::Before
        };
        let source_parent = self.table.row(&source).and_then(|row| row.parent.as_ref());
        let rows = &self.table.order.rows;
        let sibling = |row: &crate::TableRow| match &row.key {
            TableRowKey::Data(key)
                if self
                    .table
                    .row(key)
                    .is_some_and(|row| row.parent.as_ref() == source_parent) =>
            {
                Some(key.clone())
            }
            _ => None,
        };
        let target = if forward {
            rows[index + 1..]
                .iter()
                .take_while(|row| !matches!(&row.key, TableRowKey::Group { .. }))
                .find_map(sibling)
        } else {
            rows[..index]
                .iter()
                .rev()
                .take_while(|row| !matches!(&row.key, TableRowKey::Group { .. }))
                .find_map(sibling)
        };
        let Some(target) = target else { return false };
        if !self.row_eligible(
            tree,
            surface,
            seat,
            &TableRowKey::Data(target.clone()),
            Interaction::Edit,
        ) || !self.table.apply_row_move(&TableRowMove {
            source,
            target,
            zone,
        }) {
            return false;
        }
        let _ = self.focus_item(tree, surface, seat, key, window);
        true
    }

    /// Takes a model-validated reveal offset for hosts that report focus and surface transitions.
    /// Use [`Self::take_scroll_request_in`] when the receiving tree is available.
    pub fn take_scroll_request(&mut self) -> Option<f64> {
        self.take_scroll_offsets(None, None)
            .map(|offsets| offsets[1])
    }

    fn take_scroll_offsets(
        &mut self,
        tree: Option<&UiTree>,
        viewport_override: Option<RevealViewport>,
    ) -> Option<[f64; 2]> {
        if let Some(tree) = tree {
            self.validate_focus_requests(tree);
        } else {
            self.validate_focus_model();
            self.retain_scroll_requests();
        }
        let RevealViewport {
            scroll,
            size: viewport,
            sticky_groups,
        } = viewport_override.or(self.reveal_viewport)?;
        if self.scroll_requests.is_empty() {
            return None;
        }
        self.table.update_row_axis();
        let axis = self.table.row_axis.as_ref()?;
        while let Some((seat, _)) = self.scroll_requests.pop() {
            let request = self.focus.get(seat)?;
            let key = request.key.target.row();
            let index = self.table.order.index(&key)?;
            // Data rows reveal relative to the sticky header's trailing edge, even
            // when the currently visible header is being pushed out by the next one.
            let inset = if sticky_groups && matches!(key, TableRowKey::Data(_)) {
                leading_group_height(axis, &self.table.order, index).min(viewport[1])
            } else {
                0.0
            };
            let reveal = |offset, viewport, insets| match tree {
                Some(tree) => {
                    request.reveal_with_insets(tree, axis, index, offset, viewport, insets)
                }
                None => axis.scroll_to_index_with_insets(
                    index,
                    ScrollAlign::Nearest,
                    offset,
                    viewport,
                    insets,
                ),
            };
            if (viewport[1] - inset).max(0.0) == 0.0 {
                continue;
            }
            let Some(y) = reveal(scroll[1], viewport[1], [inset, 0.0]) else {
                continue;
            };
            let x = match &request.key.target {
                FocusTarget::Row(_) => scroll[0],
                FocusTarget::Cell(key) => {
                    if !self.table.columns.can_reveal(&key.column, viewport[0]) {
                        continue;
                    }
                    self.table
                        .columns
                        .reveal(&key.column, scroll[0], viewport[0])
                }
            };
            self.table.row_reading = None;
            return Some([x, y]);
        }
        None
    }

    /// Validates live seat focus before taking the reveal offset.
    pub fn take_scroll_request_in(&mut self, tree: &UiTree) -> Option<f64> {
        self.take_scroll_offsets_in(tree).map(|offsets| offsets[1])
    }

    /// Takes both reveal offsets for hosts with keyboard navigation between body cells.
    pub fn take_scroll_offsets_in(&mut self, tree: &UiTree) -> Option<[f64; 2]> {
        self.take_scroll_offsets(Some(tree), None)
    }

    /// Reports a focus ownership transition, including changes between input passes.
    pub fn note_focus_ownership_changed(&mut self, seat: SeatId) {
        self.focus.note_focus_ownership_changed(seat);
        self.focus.cancel(seat);
        self.focus_ready.remove(&seat);
        self.refresh_scroll_requests();
    }

    /// Reports a transition of the presenting surface, including a window blur.
    pub fn note_surface_presentation_changed(&mut self, surface: NodeId) {
        self.focus.note_surface_presentation_changed(surface);
        self.focus.retain(|request| request.surface != surface);
        self.focus_ready
            .retain(|seat, _| self.focus.get(*seat).is_some());
        self.refresh_scroll_requests();
    }

    /// Routes advertised header, row, and cell actions independently of the native adapter.
    pub fn handle_row_action(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        if tree.semantics_id(request.target) != request.semantics_id
            || !tree.semantic_action_allowed(surface, request.target, request.action)
        {
            return false;
        }
        if request.action == SemanticsActions::ACTIVATE {
            if let Some(column) = self
                .header_targets
                .get(&request.target)
                .map(|target| target.column.clone())
            {
                return self.sort_header(&column, false);
            }
            if let Some(key) = slot_target(&self.cell_targets, tree, request.target).cloned() {
                if !self.cells.slot_token(&key).is_some_and(|token| {
                    token.occupant().node == request.target && token.occupant().is_live_in(tree)
                }) {
                    return false;
                }
                return self.select_cell_for_seat(
                    self.interaction(tree, surface, SeatId::PRIMARY),
                    &key,
                    SelectionOp::Replace,
                );
            }
        }
        let Some(key) = slot_target(&self.row_targets, tree, request.target).cloned() else {
            return false;
        };
        self.table.prepare_rows();
        if !within(tree, request.target, self.root) || self.table.order.index(&key).is_none() {
            return false;
        }
        match (request.action, key) {
            (SemanticsActions::ACTIVATE, TableRowKey::Data(key)) => self.select_row_for_seat(
                self.interaction(tree, surface, SeatId::PRIMARY),
                &key,
                SelectionOp::Replace,
            ),
            (SemanticsActions::EXPAND, key) => self.table.set_expanded(key, true),
            (SemanticsActions::COLLAPSE, key) => self.table.set_expanded(key, false),
            _ => false,
        }
    }

    fn position_nodes(
        &mut self,
        tree: &mut UiTree,
        slots: &ResidentSlots<'_>,
        row_bands: &HashMap<&TableRowKey, NodeId>,
        header: f64,
    ) -> Result<(), TreeError> {
        self.clips.retain(|row, _| tree.kind(*row).is_some());
        let window = slots.window;
        let width = window.viewport[0];
        let regions =
            [ColumnPin::Left, ColumnPin::None, ColumnPin::Right].map(|pin| window.column_clip(pin));
        let mut bands = HashMap::<_, Vec<_>>::new();
        let mut cell_order = [Vec::new(), Vec::new(), Vec::new()];
        for row in slots.rows.iter() {
            let node = self.rows.get(&row.row.key).ok_or(TreeError::MissingNode)?;
            let parent = row_bands[&row.row.key];
            let offset = if row.sticky { row.y } else { row.y - header };
            attach(tree, parent, node)?;
            position(tree, node, [0.0, offset, width, row.height])?;
            bands.entry(parent).or_default().push(node);
            if !matches!(&row.row.key, TableRowKey::Data(_)) {
                continue;
            }
            for order in &mut cell_order {
                order.clear();
            }
            let clips = self.clips.entry(node).or_default();
            for clip in clips.iter_mut() {
                if clip.is_some_and(|id| tree.kind(id).is_none()) {
                    *clip = None;
                }
            }
            let mut positioned = [false; 3];
            for (row_key, column) in slots.columns(row) {
                let index = match column.pin {
                    ColumnPin::Left => 0,
                    ColumnPin::None => 1,
                    ColumnPin::Right => 2,
                };
                let clip = &regions[index];
                if !positioned[index] {
                    clip_node(
                        tree,
                        node,
                        &mut clips[index],
                        [clip.start, 0.0, clip.end - clip.start, row.height],
                        0,
                    )?;
                    positioned[index] = true;
                }
                let parent = clips[index].ok_or(TreeError::MissingNode)?;
                let key = CellKey {
                    row: row_key.clone(),
                    column: column.key.clone(),
                };
                let cell = self.cells.get(&key).ok_or(TreeError::MissingNode)?;
                attach(tree, parent, cell)?;
                cell_order[index].push((column.index, cell));
                position_slot(
                    tree,
                    cell,
                    [
                        column.x - regions[index].start,
                        0.0,
                        column.width,
                        row.height,
                    ],
                    window.measurement_revision.is_some(),
                )?;
            }
            for (clip, order) in clips.iter().zip(&mut cell_order) {
                if let Some(clip) = clip {
                    order.sort_unstable_by_key(|&(index, _)| index);
                    reorder_slots(tree, *clip, order.iter().map(|&(_, node)| node).collect())?;
                }
            }
            reorder_slots(tree, node, clips.iter().flatten().copied().collect())?;
        }
        for (band, order) in bands {
            reorder_slots(tree, band, order)?;
        }
        Ok(())
    }

    fn publish_collection_semantics(&mut self, tree: &mut UiTree, window: Option<&TableWindow>) {
        use SemanticsRole::{Auto, Box, Table};

        let role = |id| tree.authored_semantics(id).map_or(Auto, |sem| sem.role);
        let root = match role(self.root) {
            Auto | Table => Some(self.root),
            Box => tree
                .parent(self.root)
                .filter(|&parent| role(parent) == Table),
            _ => None,
        };
        if self.semantic_root != root {
            self.clear_collection_semantics(tree, false);
        }
        let Some(root) = root else {
            return;
        };
        let current = tree.authored_semantics(root);
        self.semantic_root = Some(root);
        self.defaulted_role |= current.is_none_or(|sem| sem.role == Auto);
        let mut sem = current.cloned().unwrap_or_default();
        sem.role = Table;
        if let Some(window) = window {
            sem.multiselectable = self.table.selected_rows.mode() == crate::SelectionMode::Multiple
                || self.table.selected_cells.mode() == crate::SelectionMode::Multiple;
            sem.size_of_set.get_or_insert(window.row_count);
        } else {
            sem.size_of_set.get_or_insert(0);
        }
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    fn publish_header_semantics(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        window_columns: &[VisibleColumn],
    ) -> Result<usize, TreeError> {
        let Some(root) = self.semantic_root else {
            return Ok(0);
        };
        let mut columns = Vec::new();
        let header = tree.children(root).iter().copied().find(|&node| {
            if node == self.root || !has_role(tree, node, SemanticsRole::Row) {
                return false;
            }
            collect_column_headers(tree, node, &mut columns);
            !columns.is_empty()
        });
        self.header_keys
            .retain(|node, _| tree.kind(*node).is_some());
        let count = window.row_count + usize::from(header.is_some());
        let keyed = header.is_some_and(|header| {
            columns.iter().any(|&column| {
                header_divider(tree, header, column).is_some()
                    || self
                        .header_keys
                        .get(&column)
                        .map(ColumnKey::as_str)
                        .or_else(|| tree.key(column))
                        .is_some_and(|key| self.table.columns.get(key).is_some())
            })
        });
        let column_count = if keyed {
            window.column_count
        } else {
            window.column_count.max(columns.len())
        };
        let mut sem = tree.authored_semantics(root).cloned().unwrap_or_default();
        sem.size_of_set = Some(count);
        tree.node_mut(root)?.set_semantics(Some(sem))?;
        let previous_targets = std::mem::take(&mut self.header_targets);
        let previous_hidden = std::mem::take(&mut self.hidden_headers);
        self.resize_targets.clear();
        let Some(header) = header else {
            self.restore_header_height(tree)?;
            for (node, target) in previous_targets {
                clear_header_activation(tree, node, target.restore_hit);
            }
            for node in previous_hidden {
                tree.set_control_hidden(node, false);
            }
            return Ok(0);
        };
        let mut sem = tree.authored_semantics(header).cloned().unwrap_or_default();
        sem.position_in_set = Some(1);
        sem.size_of_set = Some(column_count);
        tree.node_mut(header)?.set_semantics(Some(sem))?;
        let mut ranks = HashMap::new();
        let visible: HashMap<_, _> = window_columns
            .iter()
            .filter(|column| column.visible)
            .map(|column| (column.key.as_str(), column))
            .collect();
        let mut clip_height: f32 = 0.0;
        for (index, column) in columns.into_iter().enumerate() {
            let key = self
                .header_keys
                .get(&column)
                .map(ColumnKey::as_str)
                .or_else(|| tree.key(column))
                .and_then(|key| self.table.column(key))
                .map(|definition| definition.key.clone());
            let rank = if keyed {
                key.as_ref().and_then(|key| self.table.columns.rank(key))
            } else {
                Some(index)
            };
            let mut sem = tree.authored_semantics(column).cloned().unwrap_or_default();
            if let Some((clip, divider)) = header_divider(tree, header, column) {
                if let Some(style) = tree.style(clip)
                    && let Some(
                        AxisSizing::Fixed(Length::Px(height))
                        | AxisSizing::Length(Length::Px(height)),
                    ) = style.h
                {
                    clip_height = clip_height.max(height);
                }
                let geometry = key.as_ref().and_then(|key| visible.get(key.as_str()));
                tree.set_control_hidden(clip, geometry.is_none());
                if let Some(geometry) = geometry {
                    position_header(
                        tree,
                        window.column_clip(geometry.pin),
                        geometry,
                        clip,
                        column,
                        divider,
                        resize_from_left(geometry.pin, self.table.direction),
                    )?;
                    let style = tree.style(column).ok_or(TreeError::MissingNode)?;
                    let restore_hit = match style.pointer_filter {
                        PointerFilter::IgnoreSelf => {
                            tree.node_mut(column)?.set_style(style.with(|style| {
                                style.pointer_filter = PointerFilter::Pass;
                            }))?;
                            true
                        }
                        PointerFilter::Pass => previous_targets
                            .get(&column)
                            .is_some_and(|target| target.restore_hit),
                        _ => false,
                    };
                    self.header_targets.insert(
                        column,
                        HeaderTarget {
                            column: geometry.key.clone(),
                            restore_hit,
                        },
                    );
                    if self
                        .table
                        .column(&geometry.key)
                        .is_some_and(|def| def.min_size < def.max_size)
                    {
                        self.resize_targets.insert(divider, geometry.key.clone());
                    }
                    tree.set_control_hidden(divider, !self.resize_targets.contains_key(&divider));
                } else {
                    self.hidden_headers.push(clip);
                }
                let interactive = geometry.is_some();
                sem.actions.set(SemanticsActions::ACTIVATE, interactive);
                tree.set_control_activation(column, interactive);
                tree.set_control_focus_mode(
                    column,
                    interactive.then_some(fret_core::FocusMode::All),
                );
            } else if keyed && rank.is_none() {
                tree.set_control_hidden(column, true);
                self.hidden_headers.push(column);
            }
            if keyed {
                let sort = key
                    .as_ref()
                    .and_then(|key| self.table.sort.iter().find(|sort| sort.column == *key));
                if sort.is_some()
                    || sem
                        .properties
                        .as_ref()
                        .is_some_and(|props| props.sort_direction.is_some())
                {
                    sem.properties_mut().sort_direction = sort.map(|sort| match sort.direction {
                        SortDirection::Ascending => SemanticSortDirection::Ascending,
                        SortDirection::Descending => SemanticSortDirection::Descending,
                    });
                }
            }
            sem.position_in_set = rank.map(|rank| rank + 1);
            tree.node_mut(column)?.set_semantics(Some(sem))?;
            ranks.insert(column, rank.unwrap_or(usize::MAX));
        }
        self.fit_header_to_positioned_clips(tree, header, clip_height)?;
        for (node, target) in previous_targets {
            if !self.header_targets.contains_key(&node) {
                clear_header_activation(tree, node, target.restore_hit);
            }
        }
        for node in previous_hidden {
            if !self.hidden_headers.contains(&node) {
                tree.set_control_hidden(node, false);
            }
        }
        if keyed {
            order_header_columns(tree, header, &ranks)?;
        }
        if root != self.root {
            reorder_slots(tree, root, vec![header, self.root])?;
        } else {
            let parts = std::iter::once(header)
                .chain(self.bands.iter().flatten().copied())
                .collect();
            reorder_slots(tree, root, parts)?;
        }
        Ok(1)
    }

    fn fit_header_to_positioned_clips(
        &mut self,
        tree: &mut UiTree,
        header: NodeId,
        clip_height: f32,
    ) -> Result<(), TreeError> {
        if clip_height <= 0.0
            || self
                .header_height
                .is_some_and(|(node, _, _)| node != header)
        {
            self.restore_header_height(tree)?;
        }
        if clip_height <= 0.0 {
            return Ok(());
        }
        let style = tree.style(header).ok_or(TreeError::MissingNode)?;
        let authored = self
            .header_height
            .filter(|&(_, _, applied)| style.h == Some(applied))
            .map_or(style.h, |(_, authored, _)| authored);
        if !matches!(authored, None | Some(AxisSizing::Auto | AxisSizing::Fit))
            || style.height != Length::Auto
        {
            self.header_height = None;
            return Ok(());
        }
        // Absolute clips contribute no intrinsic height to the header row.
        let applied = AxisSizing::BoundedFit {
            min: Length::Px(clip_height),
            max: None,
        };
        if style.h != Some(applied) {
            tree.node_mut(header)?
                .set_style(style.with(|style| style.h = Some(applied)))?;
        }
        self.header_height = Some((header, authored, applied));
        Ok(())
    }

    fn restore_header_height(&mut self, tree: &mut UiTree) -> Result<(), TreeError> {
        if let Some((header, authored, applied)) = self.header_height.take()
            && let Some(style) = tree.style(header)
            && style.h == Some(applied)
        {
            tree.node_mut(header)?
                .set_style(style.with(|style| style.h = authored))?;
        }
        Ok(())
    }

    fn editing_pins(
        &self,
        tree: &UiTree,
        window: &TableWindow,
        columns: &[VisibleColumn],
    ) -> Vec<(VisibleRow, VisibleColumn)> {
        let mut pins = Vec::new();
        for (seat, node) in tree.focused_seats() {
            if !tree.is_text_editing(node)
                || !tree.focus_surface(seat).is_some_and(|surface| {
                    tree.can_interact_for_seat(surface, seat, node, Interaction::Edit)
                })
            {
                continue;
            }
            let Some(key) = successors(Some(node), |&node| tree.parent(node))
                .take_while(|&node| node != self.root)
                .find_map(|node| slot_target(&self.cell_targets, tree, node))
            else {
                continue;
            };
            let Some(&(index, _)) = self.table.order.positions.get(&key.row) else {
                continue;
            };
            let natural_row = window
                .rows
                .binary_search_by_key(&index, |row| row.index)
                .ok();
            let Some(rank) = self.table.columns.rank(&key.column) else {
                continue;
            };
            let natural_column = columns.binary_search_by_key(&rank, |col| col.index).ok();
            if natural_row.is_some() && natural_column.is_some() {
                continue;
            }
            let row = natural_row
                .map(|index| window.rows[index].clone())
                .or_else(|| self.table.offscreen_row(index, window));
            let column = natural_column
                .map(|index| columns[index].clone())
                .or_else(|| {
                    self.table.columns.offscreen_column(
                        &key.column,
                        &window.center_clip,
                        window.scroll[0],
                        self.table.direction,
                    )
                });
            if let (Some(row), Some(column)) = (row, column) {
                pins.push((row, column));
            }
        }
        pins
    }

    fn clear_collection_semantics(&mut self, tree: &mut UiTree, keep_role: bool) {
        self.restore_header_height(tree).unwrap_or_default();
        for node in self.hidden_headers.drain(..) {
            tree.set_control_hidden(node, false);
        }
        for (node, target) in self.header_targets.drain() {
            clear_header_activation(tree, node, target.restore_hit);
        }
        self.resize_targets.clear();
        let defaulted_role = std::mem::take(&mut self.defaulted_role);
        let Some(root) = self.semantic_root.take() else {
            return;
        };
        let Some(mut sem) = tree.authored_semantics(root).cloned() else {
            return;
        };
        if defaulted_role && !keep_role && sem.role == SemanticsRole::Table {
            sem.role = SemanticsRole::Auto;
        }
        sem.size_of_set = None;
        sem.active_descendant = None;
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    fn sort_header(&mut self, column: &ColumnKey, shift: bool) -> bool {
        self.table.toggle_sort_column(column, shift)
    }

    /// Call after dispatch to route sorting, column drags, resizing, and body marquees.
    /// A double-click queues a request for `take_auto_fit_request`.
    /// Recompute and reconcile the window after a handled input.
    pub fn handle_input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        if self.handle_resize_input(tree, None, event, response) {
            return true;
        }
        if self.handle_pointer_gesture(tree, event, response) {
            return true;
        }
        let Some(column) = tree
            .input_activation()
            .and_then(|node| self.header_targets.get(&node))
            .map(|target| target.column.clone())
        else {
            return false;
        };
        let handled =
            !response.suppressed && self.sort_header(&column, tree.input_modifiers().shift);
        response.consumed |= handled;
        handled
    }

    /// Call after `UiTree::dispatch`. On primary down, supply the skin's divider node and
    /// its column key, or pass `None` to use the default skin's registered divider.
    /// Subsequent events use the captured divider, even outside its bounds.
    /// Right-pinned and RTL center columns resize from their left edge. Primary up commits the gesture.
    /// Cancellation restores the starting width while its column specification remains current.
    pub fn handle_resize_input(
        &mut self,
        tree: &mut UiTree,
        divider: Option<(NodeId, &str)>,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let device = response.pointer_device;
        if let Some(mut resize) = self.resize.take() {
            let seat_live = tree.is_seat_stamp_live(resize.seat)
                && tree.pointer_device_seat(resize.device) == resize.seat.seat;
            let owns_pointer = seat_live
                && resize.device == device
                && resize.seat.seat == response.seat
                && !response.suppressed;
            let owns_cancel = seat_live
                && response.seat == resize.seat.seat
                && !response.suppressed
                && (matches!(event, InputEvent::Cancel { .. })
                    || matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape));
            let owns_pointer_end = owns_pointer
                && match *event {
                    InputEvent::PointerCancel { id }
                    | InputEvent::PointerUp {
                        id,
                        button: PointerButton::Primary,
                        ..
                    } => id == resize.pointer,
                    _ => false,
                };
            let live_column = self
                .table
                .column(&resize.column)
                .is_some_and(|column| column.visible && column.pin == resize.pin);
            if !seat_live
                || !live_column
                || !resize.column_is_current(&self.table)
                || !resize.occupant.is_live_in(tree)
                || !self.owns_divider(tree, resize.divider)
            {
                self.resize = Some(resize);
                let rolled_back = self.cancel_resize(tree);
                response.consumed |= rolled_back && (owns_cancel || owns_pointer_end);
                if rolled_back {
                    return true;
                }
            } else if resize.captured(tree) {
                let movement = owns_pointer
                    && matches!(*event, InputEvent::PointerMove { id, .. } if id == resize.pointer);
                if movement && let InputEvent::PointerMove { point, .. } = *event {
                    resize.update(tree, &mut self.table, self.root, point);
                    response.consumed = true;
                }
                self.resize = Some(resize);
                return movement;
            } else {
                let pointer = resize.pointer;
                let commit = owns_pointer
                    && matches!(*event, InputEvent::PointerUp { id, button: PointerButton::Primary, .. }
                    if id == pointer && response.target == Some(resize.divider)
                        && tree.pointer_capture_for_device(device, id).is_none());
                if commit && let InputEvent::PointerUp { point, .. } = *event {
                    resize.update(tree, &mut self.table, self.root, point);
                    if !resize.dragged {
                        if resize.double_click {
                            self.queue_auto_fit(tree, &resize.column, resize.divider);
                        } else {
                            self.last_resize_click = Some(ResizeClick {
                                device,
                                pointer,
                                occupant: resize.occupant,
                                column: resize.column,
                                point,
                                at: tree.input_time(),
                            });
                        }
                    }
                } else {
                    self.resize = Some(resize);
                    let rolled_back = self.cancel_resize(tree);
                    let cancelled = owns_pointer
                        && matches!(*event, InputEvent::PointerCancel { id } if id == pointer);
                    response.consumed |=
                        cancelled || rolled_back && (owns_cancel || owns_pointer_end);
                    return cancelled || rolled_back;
                }
                response.consumed = true;
                return true;
            }
        }
        let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
            ..
        } = *event
        else {
            return false;
        };
        let previous_click = self.last_resize_click.take();
        if response.suppressed || self.gesture.is_some() {
            return false;
        }
        let Some(target) = response.target else {
            return false;
        };
        let divider = divider.or_else(|| {
            successors(Some(target), |&node| tree.parent(node))
                .find_map(|node| Some((node, self.resize_targets.get(&node)?.as_str())))
        });
        let Some((divider, column)) = divider else {
            return false;
        };
        let Some(col) = self
            .table
            .column(column)
            .filter(|col| col.visible && col.min_size < col.max_size)
        else {
            return false;
        };
        let Some([x, _]) = tree
            .layout_point(self.root, point)
            .filter(|point| point[0].is_finite())
        else {
            return false;
        };
        if !within(tree, target, divider)
            || !self.owns_divider(tree, divider)
            || tree
                .pointer_capture_for_device(device, id)
                .is_some_and(|capture| {
                    capture.target != target
                        || capture.button != PointerButton::Primary
                        || capture.cancel_on_escape
                        || capture.pointer_lock
                })
        {
            return false;
        }
        let (Some(occupant), Some(column_revision)) = (
            tree.occupant_id(divider),
            self.table.columns.revision(column),
        ) else {
            return false;
        };
        let double_click = previous_click.is_some_and(|click| {
            click.device == device
                && click.pointer == id
                && click.occupant == occupant
                && click.column == col.key
                && (0.0..=0.5).contains(&(tree.input_time() - click.at))
                && !beyond_slop(tree, id, click.point, point)
        });
        let resize = Resize {
            device,
            pointer: id,
            seat: tree.seat_stamp(response.seat),
            occupant,
            pin: col.pin,
            point,
            dragged: false,
            double_click,
            divider,
            column: col.key.clone(),
            column_revision,
            x,
            width: col.size,
            direction: if resize_from_left(col.pin, tree.resolved_layout_direction(self.root)) {
                -1.0
            } else {
                1.0
            },
        };
        if !tree.capture_edit_pointer_for_device(device, resize.capture()) {
            return false;
        }
        self.auto_fit = None;
        self.resize = Some(resize);
        response.consumed = true;
        true
    }

    fn owns_divider(&self, tree: &UiTree, divider: NodeId) -> bool {
        within(tree, divider, self.root)
            || self.semantic_root.is_some_and(|root| {
                self.resize_targets.contains_key(&divider) && within(tree, divider, root)
            })
    }

    fn release_resize(&mut self, tree: &mut UiTree) {
        if let Some(resize) = self.resize.take() {
            resize.release(tree);
        }
    }

    fn cancel_resize(&mut self, tree: &mut UiTree) -> bool {
        self.last_resize_click = None;
        self.auto_fit = None;
        if let Some((resize, changed)) = self.rollback_resize() {
            resize.release(tree);
            return changed;
        }
        false
    }

    fn rollback_resize(&mut self) -> Option<(Resize, bool)> {
        let resize = self.resize.take()?;
        let changed = resize.column_is_current(&self.table)
            && self
                .table
                .resize_column(&resize.column, f64::from(resize.width));
        Some((resize, changed))
    }

    fn clear_nodes(
        &mut self,
        tree: &mut UiTree,
        mut change: impl FnMut(&mut UiTree, TableNodeChange<'_>),
    ) {
        self.cancel_pointer_gesture(tree);
        self.gesture_viewport = None;
        self.gesture_columns.clear();
        self.cells.reconcile(tree, [], |tree, event| {
            change(tree, TableNodeChange::Cell(event))
        });
        self.rows.reconcile(tree, [], |tree, event| {
            change(tree, TableNodeChange::Row(event))
        });
        self.clips.clear();
        self.row_targets.clear();
        self.cell_targets.clear();
        self.disabled_rows.clear();
        self.disabled_cells.clear();
        self.resident_measurements = None;
        self.focus.clear();
        self.focus_ready.clear();
        self.typeahead.clear();
        if std::mem::take(&mut self.managed_focus_mode)
            && tree.focus_mode(self.root) == fret_core::FocusMode::Accessibility
        {
            tree.set_control_focus_mode(self.root, None);
        }
        self.scroll_requests.clear();
        self.reveal_viewport = None;
        for band in self.bands.iter_mut().filter_map(Option::take) {
            let _ = tree.remove_subtree(band);
        }
    }
}

struct ResidentSlots<'a> {
    window: &'a TableWindow,
    columns: &'a [VisibleColumn],
    rows: Cow<'a, [VisibleRow]>,
    extra_columns: HashMap<RowKey, Vec<VisibleColumn>>,
}

impl<'a> ResidentSlots<'a> {
    fn new(
        window: &'a TableWindow,
        columns: &'a [VisibleColumn],
        pins: Vec<(VisibleRow, VisibleColumn)>,
    ) -> Self {
        let mut slots = Self {
            window,
            columns,
            rows: Cow::Borrowed(&window.rows),
            extra_columns: HashMap::new(),
        };
        for (row, column) in pins {
            let TableRowKey::Data(key) = &row.row.key else {
                continue;
            };
            let columns = slots.extra_columns.entry(key.clone()).or_default();
            if !columns.iter().any(|extra| extra.index == column.index) {
                columns.push(column);
            }
            if let Err(index) = slots.rows.binary_search_by_key(&row.index, |row| row.index) {
                slots.rows.to_mut().insert(index, row);
            }
        }
        slots
    }

    fn columns<'b>(
        &'b self,
        row: &'b VisibleRow,
    ) -> impl Iterator<Item = (&'b RowKey, &'b VisibleColumn)> + 'b {
        let key = match &row.row.key {
            TableRowKey::Data(key) => Some(key),
            TableRowKey::Group { .. } => None,
        };
        key.into_iter().flat_map(move |key| {
            let columns = self.extra_columns.get(key).map_or(self.columns, |_| {
                if self
                    .window
                    .rows
                    .binary_search_by_key(&row.index, |row| row.index)
                    .is_ok()
                {
                    self.columns
                } else {
                    &[]
                }
            });
            columns
                .iter()
                .chain(self.extra_columns.get(key).into_iter().flatten())
                .map(move |column| (key, column))
        })
    }
}

struct Navigation<'order, K, I, F> {
    keys: I,
    eligible: F,
    order: PhantomData<&'order K>,
}

impl<'order, K: 'order, I, F> CollectionTopology<K> for Navigation<'order, K, I, F>
where
    I: DoubleEndedIterator<Item = &'order K> + Clone,
    F: Fn(&K) -> bool,
{
    fn eligibility(&self, key: &K) -> ItemEligibility {
        let mut flags = ItemEligibility::EXISTS | ItemEligibility::VISIBLE;
        flags.set(ItemEligibility::FOCUSABLE, (self.eligible)(key));
        flags
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a K>
    where
        K: 'a,
    {
        self.keys.clone().map(|key| key as &'a K)
    }
}

/// Starts the delegate at the indexed candidate, so it only visits intervening ineligible keys.
fn navigate_indexed<'a, K: Eq + Clone + 'a>(
    keys: impl DoubleEndedIterator<Item = &'a K> + Clone,
    eligible: impl Fn(&K) -> bool,
    direction: NavDirection,
) -> Option<K> {
    let topology = Navigation {
        keys,
        eligible,
        order: PhantomData,
    };
    let orientation = match direction {
        NavDirection::Left | NavDirection::Right => Orientation::Horizontal,
        _ => Orientation::Vertical,
    };
    LinearNavDelegate::new(orientation, false, 1)
        .navigate(&topology, None, direction)
        .cloned()
}

fn slot_target<'a, K>(targets: &'a SlotTargets<K>, tree: &UiTree, node: NodeId) -> Option<&'a K> {
    let (key, occupant) = targets.get(&node)?;
    occupant.is_live_in(tree).then_some(key)
}

fn band_fits_clip(start: f64, size: f64, clip: Range<f64>) -> bool {
    let available = clip.end - clip.start;
    let overlap = (start + size).min(clip.end) - start.max(clip.start);
    overlap > 0.0 && overlap + 0.0001 >= size.min(available)
}

fn laid_out_clips_allow_focus(tree: &UiTree, root: NodeId, node: NodeId) -> bool {
    let Some(bounds) = tree.bounds(node) else {
        return false;
    };
    successors(tree.parent(node), |&parent| tree.parent(parent))
        .take_while(|&parent| parent != root)
        .filter(|&parent| tree.style(parent).is_some_and(|style| style.clip_children))
        .all(|parent| {
            tree.bounds(parent).is_some_and(|clip| {
                band_fits_clip(
                    f64::from(bounds.y),
                    f64::from(bounds.height),
                    f64::from(clip.y)..f64::from(clip.y + clip.height),
                ) && (bounds.width == 0.0
                    || band_fits_clip(
                        f64::from(bounds.x),
                        f64::from(bounds.width),
                        f64::from(clip.x)..f64::from(clip.x + clip.width),
                    ))
            })
        })
}

fn reorder_slots(tree: &mut UiTree, parent: NodeId, order: Vec<NodeId>) -> Result<(), TreeError> {
    let children = tree.children(parent);
    if children.len() == order.len() {
        return tree.reorder_children(parent, &order);
    }
    let mut ordered_slots = order.iter().copied();
    let children: Vec<_> = children
        .iter()
        .copied()
        .map(|child| {
            if order.contains(&child) {
                ordered_slots.next().unwrap_or(child)
            } else {
                child
            }
        })
        .collect();
    tree.reorder_children(parent, &children)
}

fn has_role(tree: &UiTree, node: NodeId, role: SemanticsRole) -> bool {
    tree.authored_semantics(node)
        .is_some_and(|sem| sem.role == role)
}

fn collect_column_headers(tree: &UiTree, row: NodeId, columns: &mut Vec<NodeId>) {
    let mut pending: Vec<_> = tree.children(row).iter().copied().rev().collect();
    while let Some(node) = pending.pop() {
        match tree
            .authored_semantics(node)
            .map_or(SemanticsRole::Auto, |sem| sem.role)
        {
            SemanticsRole::ColumnHeader => columns.push(node),
            SemanticsRole::Box | SemanticsRole::Auto => {
                pending.extend(tree.children(node).iter().copied().rev())
            }
            _ => {}
        }
    }
}

fn header_divider(tree: &UiTree, header: NodeId, column: NodeId) -> Option<(NodeId, NodeId)> {
    let clip = tree.parent(column)?;
    if tree.parent(clip) != Some(header) || !tree.node_clips_children(clip) {
        return None;
    }
    tree.children(clip)
        .iter()
        .copied()
        .find(|&node| tree.key(node) == Some(RESIZE_DIVIDER_KEY))
        .map(|divider| (clip, divider))
}

fn column_x(window: &TableWindow, column: &VisibleColumn, direction: Direction) -> f64 {
    if column.pin == ColumnPin::None && window.direction != direction {
        center_x(&window.center_clip, Direction::Rtl, column.x, column.width)
    } else {
        column.x
    }
}

fn resize_from_left(pin: ColumnPin, direction: Direction) -> bool {
    pin == ColumnPin::Right || (pin == ColumnPin::None && direction.is_rtl())
}

fn position_header(
    tree: &mut UiTree,
    region: Range<f64>,
    geometry: &VisibleColumn,
    clip: NodeId,
    column: NodeId,
    divider: NodeId,
    from_left: bool,
) -> Result<(), TreeError> {
    let start = geometry.x.max(region.start);
    let end = (geometry.x + geometry.width).min(region.end);
    let edge = if from_left {
        geometry.x
    } else {
        geometry.x + geometry.width - 8.0_f64.min(geometry.width)
    };
    position_inline(tree, clip, start, (end - start).max(0.0))?;
    position_inline(tree, column, geometry.x - start, geometry.width)?;
    position_inline(tree, divider, edge - start, 8.0_f64.min(geometry.width))
}

fn clear_header_activation(tree: &mut UiTree, node: NodeId, restore_hit: bool) {
    tree.set_control_activation(node, false);
    tree.set_control_focus_mode(node, None);
    if restore_hit
        && let Some(style) = tree.style(node)
        && style.pointer_filter == PointerFilter::Pass
    {
        tree.node_mut(node)
            .and_then(|mut node| {
                node.set_style(style.with(|style| {
                    style.pointer_filter = PointerFilter::IgnoreSelf;
                }))
            })
            .unwrap_or_default();
    }
    if let Some(mut sem) = tree.authored_semantics(node).cloned() {
        sem.actions.remove(SemanticsActions::ACTIVATE);
        tree.node_mut(node)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }
}

fn order_header_columns(
    tree: &mut UiTree,
    node: NodeId,
    ranks: &HashMap<NodeId, usize>,
) -> Result<Option<usize>, TreeError> {
    if let Some(&rank) = ranks.get(&node) {
        return Ok(Some(rank));
    }
    let mut children = Vec::new();
    for child in tree.children(node).to_vec() {
        if let Some(rank) = order_header_columns(tree, child, ranks)? {
            children.push((rank, child));
        }
    }
    children.sort_by_key(|(rank, _)| *rank);
    if children.len() > 1 {
        reorder_slots(
            tree,
            node,
            children.iter().map(|(_, child)| *child).collect(),
        )?;
    }
    Ok(children.first().map(|(rank, _)| *rank))
}

fn row_search_label<'a>(
    table: &'a Table,
    slots: &NodePool<TableRowKey>,
    tree: &'a UiTree,
    key: &'a TableRowKey,
) -> &'a str {
    if let Some(label) = slots
        .get(key)
        .and_then(|node| tree.authored_semantics(node))
        .and_then(|sem| sem.label.as_deref())
        .filter(|label| *label != row_name(key))
    {
        return label;
    }
    if let TableRowKey::Data(key) = key
        && let Some(row) = table.row(key)
        && let Some(text) = table
            .columns()
            .iter()
            .filter(|col| col.visible)
            .filter_map(|col| row.cell(&col.key))
            .find_map(fret_core::UiValue::as_str)
    {
        return text;
    }
    row_name(key)
}

fn row_name(key: &TableRowKey) -> &str {
    match key {
        TableRowKey::Data(key) => key.as_str(),
        TableRowKey::Group { column, .. } => column.as_str(),
    }
}

fn attach(tree: &mut UiTree, parent: NodeId, node: NodeId) -> Result<(), TreeError> {
    if tree.parent(node) != Some(parent) {
        tree.append_child(parent, node)?;
    }
    Ok(())
}

fn clip_node(
    tree: &mut UiTree,
    parent: NodeId,
    slot: &mut Option<NodeId>,
    rect: [f64; 4],
    z_index: i32,
) -> Result<NodeId, TreeError> {
    let node = if let Some(id) = slot.filter(|&node| tree.kind(node).is_some()) {
        id
    } else {
        let node = tree.spawn_child(
            parent,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.clip_children = true;
                style.pointer_filter = PointerFilter::IgnoreSelf;
                style.z_index = z_index;
            }),
        )?;
        *slot = Some(node);
        node
    };
    position(tree, node, rect)?;
    Ok(node)
}

fn position(tree: &mut UiTree, node: NodeId, rect: [f64; 4]) -> Result<(), TreeError> {
    position_slot(tree, node, rect, false)
}

fn position_slot(
    tree: &mut UiTree,
    node: NodeId,
    rect: [f64; 4],
    natural_height: bool,
) -> Result<(), TreeError> {
    let [left, top, width, height] = rect.map(|value| Length::Px(value as f32));
    let height = if natural_height { Length::Auto } else { height };
    let style = tree.style(node).ok_or(TreeError::MissingNode)?;
    let inset = EdgeInsets {
        left: Some(left),
        top,
        ..Default::default()
    };
    if (style.position, style.width, style.height, style.inset)
        != (Position::Absolute, width, height, inset)
    {
        tree.node_mut(node)?.set_style(style.with(|style| {
            style.position = Position::Absolute;
            style.width = width;
            style.height = height;
            style.inset = inset;
        }))?;
    }
    Ok(())
}

fn position_inline(tree: &mut UiTree, node: NodeId, x: f64, width: f64) -> Result<(), TreeError> {
    let left = Length::Px(x as f32);
    let width = Length::Px(width as f32);
    let inset = EdgeInsets {
        left: Some(left),
        top: Length::Px(0.0),
        ..Default::default()
    };
    let style = tree.style(node).ok_or(TreeError::MissingNode)?;
    let w = style.w.map(|_| AxisSizing::Fixed(width));
    if (style.position, style.width, style.w, style.inset) != (Position::Absolute, width, w, inset)
    {
        tree.node_mut(node)?.set_style(style.with(|style| {
            style.position = Position::Absolute;
            style.width = width;
            style.w = w;
            style.inset = inset;
        }))?;
    }
    Ok(())
}

fn within(tree: &UiTree, node: NodeId, root: NodeId) -> bool {
    successors(Some(node), |&node| tree.parent(node)).any(|node| node == root)
}
