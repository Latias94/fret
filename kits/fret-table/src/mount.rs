use std::{borrow::Cow, collections::HashMap, iter::successors, time::Duration};

use fret_base::{NodePool, NodeSlotToken, PoolChange, Typeahead, VirtualFocus};
use fret_core::{
    InputEvent, InputResponse, Modifiers, NodeId, NodeKind, NodeStyle, PointerButton,
    PointerFilter, PointerId, PseudoState, SeatId, TreeError, UiTree,
    behaviors::Interaction,
    input::{DropZone, KeyCode, NavDirection, PointerCapture},
    layout::{EdgeInsets, Length, Position},
    semantics::{
        SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole,
        SortDirection as SemanticSortDirection,
    },
};
use fret_data::{
    DataStore, ValueKind,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
};

use crate::{
    CellKey, ColumnKey, ColumnPin, DEFAULT_ROW_HEIGHT, RowKey, SortColumn, SortDirection, Table,
    TableRowKey, TableRowMove, TableWindow, VisibleColumn, VisibleRow,
};

const ROW_HEIGHT_PROP: &str = "row-height";
const RESIZE_DIVIDER_KEY: &str = "data_table_resize";

/// Compile with this spec and enable `MountOptions::track_changes` when mounting.
/// `row-height` accepts a positive logical pixel length and defaults to 24.
/// A viewport with `role=box` can share its parent table's semantics with a fixed header.
pub const DATA_TABLE_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_table",
    &[CustomPropSpec {
        name: ROW_HEIGHT_PROP,
        kind: ValueKind::Length,
        required: false,
    }],
);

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
                let divider = table
                    .rollback_resize()
                    .filter(|resize| resize.captured(tree));
                reset.extend(divider.map(|resize| resize.divider));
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
            table.clear_nodes(tree, |tree, change| {
                if let TableNodeChange::Cell(PoolChange::Remove { node, .. })
                | TableNodeChange::Row(PoolChange::Remove { node, .. }) = change
                {
                    on_remove(tree, node);
                }
            });
            table.clear_collection_semantics(tree, keep_role);
        }
    }
}

/// The skin can replace node content and subscriptions when a key changes.
#[derive(Debug)]
pub enum TableNodeChange<'a> {
    Row(PoolChange<'a, TableRowKey>),
    Cell(PoolChange<'a, CellKey>),
}

#[derive(Debug)]
struct Resize {
    pointer: PointerId,
    divider: NodeId,
    column: ColumnKey,
    x: f32,
    width: f32,
    direction: f64,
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
}

#[derive(Debug)]
struct FocusRequest {
    target: FocusTarget,
    reveal: bool,
}

impl Resize {
    fn capture(&self) -> PointerCapture {
        PointerCapture {
            id: self.pointer,
            button: PointerButton::Primary,
            target: self.divider,
            pointer_lock: false,
            cancel_on_escape: true,
        }
    }

    fn captured(&self, tree: &UiTree) -> bool {
        tree.pointer_capture(self.pointer) == Some(self.capture())
    }

    fn apply(&self, table: &mut Table, x: f32) {
        let size = f64::from(self.width) + (f64::from(x) - f64::from(self.x)) * self.direction;
        table.set_column_size(&self.column, size);
    }
}

/// The table model, retained node slots, and active resize gesture for one custom tag.
#[derive(Debug)]
pub struct MountedTable {
    pub table: Table,
    root: NodeId,
    authored_row_height: f32,
    semantic_root: Option<NodeId>,
    defaulted_role: bool,
    hidden_headers: Vec<NodeId>,
    header_targets: HashMap<NodeId, ColumnKey>,
    resize_targets: HashMap<NodeId, ColumnKey>,
    rows: NodePool<TableRowKey>,
    cells: NodePool<CellKey>,
    pending_cells: Vec<(CellKey, NodeId, Option<CellKey>)>,
    bands: [Option<NodeId>; 3],
    clips: HashMap<NodeId, [Option<NodeId>; 3]>,
    row_targets: HashMap<NodeId, TableRowKey>,
    cell_targets: HashMap<NodeId, CellKey>,
    focus: VirtualFocus<FocusRequest>,
    focus_ready: HashMap<SeatId, (u64, NodeSlotToken, Option<u64>)>,
    focus_revision: u64,
    managed_focus_mode: bool,
    typeahead: HashMap<SeatId, Typeahead>,
    scroll_requests: Vec<(SeatId, u64)>,
    reveal_viewport: Option<([f64; 2], [f64; 2])>,
    resize: Option<Resize>,
}

impl MountedTable {
    fn new(root: NodeId) -> Self {
        Self {
            table: Table::default(),
            root,
            authored_row_height: DEFAULT_ROW_HEIGHT,
            semantic_root: None,
            defaulted_role: false,
            hidden_headers: Vec::new(),
            header_targets: HashMap::new(),
            resize_targets: HashMap::new(),
            rows: NodePool::default(),
            cells: NodePool::default(),
            pending_cells: Vec::new(),
            bands: [None; 3],
            clips: HashMap::new(),
            row_targets: HashMap::new(),
            cell_targets: HashMap::new(),
            focus: VirtualFocus::default(),
            focus_ready: HashMap::new(),
            focus_revision: 0,
            managed_focus_mode: false,
            typeahead: HashMap::new(),
            scroll_requests: Vec::new(),
            reveal_viewport: None,
            resize: None,
        }
    }

    pub fn row_node(&self, key: &TableRowKey) -> Option<NodeId> {
        self.rows.get(key)
    }

    pub fn cell_node(&self, key: &CellKey) -> Option<NodeId> {
        self.cells.get(key)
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
        if tree.kind(root).is_none() {
            return Err(TreeError::MissingNode);
        }
        self.validate_focus_requests(tree);
        let existing_focus: Vec<_> = self
            .focus
            .iter()
            .filter_map(|request| Some((request.seat, self.focus_slot(&request.key.target)?)))
            .collect();
        let pins = self.editing_pins(tree, window);
        let slots = ResidentSlots::new(window, pins);
        self.park_recycled_focus(tree, &slots);
        let [width, height] = window.viewport;
        let sticky_row = slots.rows.iter().find(|row| row.sticky);
        let header = sticky_row.map_or(0.0, |row| (row.y + row.height).clamp(0.0, height));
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
        let header_count = self.publish_header_semantics(tree, window)?;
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
                self.row_targets.insert(node, row.row.key.clone());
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
                    tree.node_mut(node)?.set_semantics(Some(sem))?;
                    if tree.focus_mode(node) == fret_core::FocusMode::None {
                        tree.set_control_focus_mode(
                            node,
                            Some(fret_core::FocusMode::Accessibility),
                        );
                    }
                    self.cell_targets.insert(node, key);
                }
            }
        }
        self.stage_focus(tree, window, &existing_focus);
        self.commit_ready_focus(tree, false);
        Ok(())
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
        if !self.focus.request(
            tree,
            surface,
            self.root,
            seat,
            FocusRequest { target, reveal },
        ) {
            return false;
        }
        self.focus_ready.remove(&seat);
        self.reveal_viewport = Some((window.scroll, window.viewport));
        self.refresh_scroll_requests();
        self.publish_active_descendant(tree);
        true
    }

    fn park_recycled_focus(&mut self, tree: &mut UiTree, slots: &ResidentSlots<'_>) {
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
                let key = target.row();
                let index = self.table.order.index(&key)?;
                let row = slots
                    .rows
                    .binary_search_by_key(&index, |row| row.index)
                    .ok()
                    .map(|index| &slots.rows[index]);
                let survives = row.is_some_and(|row| match &target {
                    FocusTarget::Row(_) => true,
                    FocusTarget::Cell(key) => {
                        slots.columns(row).any(|(_, col)| col.key == key.column)
                    }
                });
                (!survives).then_some((seat, target, tree.focus_surface(seat)?))
            })
            .collect();
        for (seat, target, surface) in leaving {
            self.request_focus(tree, surface, seat, target, false, slots.window);
        }
    }

    fn focus_slot(&self, target: &FocusTarget) -> Option<NodeSlotToken> {
        match target {
            FocusTarget::Row(key) => self.rows.slot_token(key),
            FocusTarget::Cell(key) => self.cells.slot_token(key),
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
        self.focus
            .retain(|request| request.is_current(tree, self.root));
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
        existing: &[(SeatId, NodeSlotToken)],
    ) {
        self.focus_ready.clear();
        for request in self.focus.iter() {
            let target = &request.key.target;
            let key = target.row();
            let Some(index) = self.table.order.index(&key) else {
                continue;
            };
            let row = window
                .rows
                .binary_search_by_key(&index, |row| row.index)
                .ok()
                .map(|index| &window.rows[index])
                .filter(|row| row.visible && row.row.key == key);
            let Some(row) = row else {
                continue;
            };
            let column = match target {
                FocusTarget::Row(_) => None,
                FocusTarget::Cell(key) => {
                    let Some(column) = window
                        .columns
                        .iter()
                        .find(|column| column.visible && column.key == key.column)
                    else {
                        continue;
                    };
                    Some(column)
                }
            };
            if let Some(token) = self.focus_slot(target) {
                let (x, width) =
                    column.map_or((0.0, window.viewport[0]), |column| (column.x, column.width));
                let node = match target {
                    FocusTarget::Row(key) => self.rows.get(key),
                    FocusTarget::Cell(key) => self.cells.get(key),
                };
                let already_laid_out = existing.contains(&(request.seat, token))
                    && tree.settled_layout_revision() != 0
                    && tree
                        .bounds(self.root)
                        .zip(node.and_then(|node| tree.bounds(node)))
                        .is_some_and(|(root, bounds)| {
                            (f64::from(bounds.y - root.y) - row.y).abs() < 0.5
                                && (f64::from(bounds.x - root.x) - x).abs() < 0.5
                                && (f64::from(bounds.height) - row.height).abs() < 0.5
                                && (f64::from(bounds.width) - width).abs() < 0.5
                        });
                let wait_for_layout = (!already_laid_out).then(|| tree.settled_layout_revision());
                self.focus_ready
                    .insert(request.seat, (request.sequence, token, wait_for_layout));
            }
        }
        self.reveal_viewport = Some((window.scroll, window.viewport));
        self.refresh_scroll_requests();
    }

    /// Commits the staged slot after the host has laid out its surface.
    pub fn settle_focus(&mut self, tree: &mut UiTree) {
        self.commit_ready_focus(tree, true);
    }

    fn commit_ready_focus(&mut self, tree: &mut UiTree, layout_completed: bool) {
        self.validate_focus_requests(tree);
        self.focus.retain(|request| {
            let Some(&(sequence, token, wait_for_layout)) = self.focus_ready.get(&request.seat)
            else {
                return true;
            };
            if !layout_completed && wait_for_layout == Some(tree.settled_layout_revision()) {
                return true;
            }
            self.focus_ready.remove(&request.seat);
            let node = match &request.key.target {
                FocusTarget::Row(key) => self.rows.resolve_slot(tree, key, token),
                FocusTarget::Cell(key) => self.cells.resolve_slot(tree, key, token),
            };
            if sequence == request.sequence
                && let Some(node) = node
                && tree.bounds(node).is_some()
                && within(tree, node, self.root)
                && tree.can_interact_for_seat(
                    request.surface,
                    request.seat,
                    node,
                    Interaction::Activate,
                )
                && !tree.navigate_focus_for_seat(request.surface, request.seat, node)
            {
                let _ = tree.set_focus_for_seat(request.surface, request.seat, node);
            }
            false
        });
        self.retain_scroll_requests();
        self.publish_active_descendant(tree);
    }

    fn publish_active_descendant(&self, tree: &mut UiTree) {
        let Some(root) = self.semantic_root else {
            return;
        };
        let active = tree.focused().filter(|node| {
            self.row_targets.contains_key(node) || self.cell_targets.contains_key(node)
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
        tree.can_interact_for_seat(
            surface,
            seat,
            self.rows.get(key).unwrap_or(self.root),
            intent,
        )
    }

    fn focused_item(&self, tree: &UiTree, seat: SeatId) -> Option<FocusTarget> {
        let node = tree.focused_for_seat(seat)?;
        if node == self.root {
            self.focus
                .get(seat)
                .map(|request| request.key.target.clone())
        } else if let Some(key) = self.cell_targets.get(&node) {
            Some(FocusTarget::Cell(key.clone()))
        } else {
            self.row_targets.get(&node).cloned().map(FocusTarget::Row)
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
        let seat = event.seat();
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
                return self.handle_cell_key(tree, window, event, surface, key);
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
        if let Some(text) = Typeahead::input_text(event, false) {
            let now = Duration::try_from_secs_f64(tree.input_time()).unwrap_or(Duration::MAX);
            let matcher = self.typeahead.entry(seat).or_default();
            if matcher.push(now, text) {
                let table = &self.table;
                let slots = &self.rows;
                let rows = &table.order.rows;
                let next = matcher.find(rows.len(), Some(current), |index| {
                    let key = &rows[index].key;
                    tree.can_interact_for_seat(
                        surface,
                        seat,
                        slots.get(key).unwrap_or(self.root),
                        Interaction::Activate,
                    )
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
                    return self.table.select_all_rows();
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
        let (start, forwards) = match code {
            KeyCode::Arrow(NavDirection::Up) => (current.saturating_sub(1), false),
            KeyCode::Arrow(NavDirection::Down) => ((current + 1).min(last), true),
            KeyCode::Home => (0, true),
            KeyCode::End => (last, false),
            KeyCode::PageUp | KeyCode::PageDown if !primary => {
                let forwards = code == KeyCode::PageDown;
                let Some(next) = self.table.page_row(current, window.viewport[1], forwards) else {
                    return false;
                };
                (next.min(last), forwards)
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                return match key {
                    TableRowKey::Data(key) => self.table.select_row(&key, modifiers.shift, primary),
                    TableRowKey::Group { .. } => {
                        let expanded = self.table.order.rows[current].expanded;
                        self.table.set_expanded(key, !expanded)
                    }
                };
            }
            _ => return false,
        };
        let eligible = |index: usize| {
            let key = &self.table.order.rows[index].key;
            self.row_eligible(tree, surface, seat, key, Interaction::Activate)
                .then(|| key.clone())
        };
        let key = if forwards {
            (start..=last).find_map(eligible)
        } else {
            (0..=start).rev().find_map(eligible)
        };
        let Some(key) = key else { return true };
        if let TableRowKey::Data(row) = &key
            && (!primary || modifiers.shift)
        {
            self.table.select_row(row, modifiers.shift, false);
        }
        self.focus_item(tree, surface, seat, key, window)
    }

    fn handle_cell_key(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        event: &InputEvent,
        surface: NodeId,
        mut key: CellKey,
    ) -> bool {
        let seat = event.seat();
        let node = self.cells.get(&key).unwrap_or(self.root);
        if !tree.window_has_focus(surface)
            || !tree.can_interact_for_seat(surface, seat, node, Interaction::Activate)
        {
            return false;
        }
        let (direction, extend) = match event {
            InputEvent::KeyDown { stroke, .. } if !stroke.modifiers.shortcut() => {
                match stroke.key {
                    KeyCode::Arrow(direction) => (direction, stroke.modifiers.shift),
                    KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                        return self.table.select_cell(
                            &key.row,
                            &key.column,
                            stroke.modifiers.shift,
                            false,
                        );
                    }
                    _ => return false,
                }
            }
            InputEvent::Navigate { direction, .. } => (*direction, false),
            _ => return false,
        };
        match direction {
            NavDirection::Left | NavDirection::Right => {
                let Some(rank) = self.table.columns.rank(&key.column) else {
                    return false;
                };
                key.column = self
                    .table
                    .columns
                    .adjacent(rank, direction == NavDirection::Right)
                    .clone();
            }
            NavDirection::Up | NavDirection::Down => {
                let Some(&(_, index)) = self.table.order.positions.get(&key.row) else {
                    return false;
                };
                let rows = &self.table.order.selectable;
                let (start, end) = if direction == NavDirection::Up {
                    (0, index)
                } else {
                    (index + 1, rows.len())
                };
                let mut rows = rows[start..end].iter();
                let mut next = || {
                    if direction == NavDirection::Up {
                        rows.next_back()
                    } else {
                        rows.next()
                    }
                };
                while let Some(row) = next() {
                    if self.row_eligible(
                        tree,
                        surface,
                        seat,
                        &TableRowKey::Data(row.clone()),
                        Interaction::Activate,
                    ) {
                        key.row = row.clone();
                        break;
                    }
                }
            }
            _ => return false,
        }
        if let Some(node) = self.cells.get(&key)
            && !tree.can_interact_for_seat(surface, seat, node, Interaction::Activate)
        {
            return true;
        }
        if extend {
            self.table.select_cell(&key.row, &key.column, true, false);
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
        self.take_scroll_offsets().map(|offsets| offsets[1])
    }

    fn take_scroll_offsets(&mut self) -> Option<[f64; 2]> {
        self.validate_focus_model();
        self.retain_scroll_requests();
        let (scroll, viewport) = self.reveal_viewport?;
        let (seat, _) = self.scroll_requests.pop()?;
        let request = self.focus.get(seat)?;
        let index = self.table.order.index(&request.key.target.row())?;
        let x = match &request.key.target {
            FocusTarget::Row(_) => scroll[0],
            FocusTarget::Cell(key) => {
                self.table
                    .columns
                    .reveal(&key.column, scroll[0], viewport[0])
            }
        };
        Some([x, self.table.reveal_row(index, scroll[1], viewport[1])?])
    }

    /// Validates live seat focus before taking the reveal offset.
    pub fn take_scroll_request_in(&mut self, tree: &UiTree) -> Option<f64> {
        self.validate_focus_requests(tree);
        self.take_scroll_request()
    }

    /// Takes both reveal offsets for hosts with keyboard navigation between body cells.
    pub fn take_scroll_offsets_in(&mut self, tree: &UiTree) -> Option<[f64; 2]> {
        self.validate_focus_requests(tree);
        self.take_scroll_offsets()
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

    /// Routes the advertised row action without depending on a native accessibility adapter.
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
        if request.action == SemanticsActions::ACTIVATE
            && let Some(column) = self.header_targets.get(&request.target).cloned()
        {
            return self.sort_header(&column);
        }
        let Some(key) = self.row_targets.get(&request.target).cloned() else {
            return false;
        };
        match (request.action, key) {
            (SemanticsActions::ACTIVATE, TableRowKey::Data(key)) => {
                self.table.select_row(&key, false, false)
            }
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
                position(
                    tree,
                    cell,
                    [
                        column.x - regions[index].start,
                        0.0,
                        column.width,
                        row.height,
                    ],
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
            sem.multiselectable = self.table.selected_rows.mode == crate::SelectionMode::Multiple
                || self.table.selected_cells.mode == crate::SelectionMode::Multiple;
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
        let count = window.row_count + usize::from(header.is_some());
        let keyed = header.is_some_and(|header| {
            columns.iter().any(|&column| {
                header_divider(tree, header, column).is_some()
                    || tree
                        .key(column)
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
            for node in previous_targets.into_keys() {
                clear_header_activation(tree, node);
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
        let visible: HashMap<_, _> = window
            .columns
            .iter()
            .filter(|column| column.visible)
            .map(|column| (column.key.as_str(), column))
            .collect();
        for (index, column) in columns.into_iter().enumerate() {
            let key = tree
                .key(column)
                .and_then(|key| self.table.column(key))
                .map(|definition| definition.key.clone());
            let rank = if keyed {
                key.as_ref().and_then(|key| self.table.columns.rank(key))
            } else {
                Some(index)
            };
            let mut sem = tree.authored_semantics(column).cloned().unwrap_or_default();
            if let Some((clip, divider)) = header_divider(tree, header, column) {
                let geometry = key.as_ref().and_then(|key| visible.get(key.as_str()));
                tree.set_control_hidden(clip, geometry.is_none());
                if let Some(geometry) = geometry {
                    position_header(tree, window, geometry, clip, column, divider)?;
                    self.header_targets.insert(column, geometry.key.clone());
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
        for node in previous_targets.into_keys() {
            if !self.header_targets.contains_key(&node) {
                clear_header_activation(tree, node);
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

    fn editing_pins(
        &self,
        tree: &UiTree,
        window: &TableWindow,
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
                .find_map(|node| self.cell_targets.get(&node))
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
            let natural_column = window
                .columns
                .binary_search_by_key(&rank, |col| col.index)
                .ok();
            if natural_row.is_some() && natural_column.is_some() {
                continue;
            }
            let row = natural_row
                .map(|index| window.rows[index].clone())
                .or_else(|| self.table.offscreen_row(index, window));
            let column = natural_column
                .map(|index| window.columns[index].clone())
                .or_else(|| {
                    self.table.columns.offscreen_column(
                        &key.column,
                        window.center_clip.start,
                        window.scroll[0],
                    )
                });
            if let (Some(row), Some(column)) = (row, column) {
                pins.push((row, column));
            }
        }
        pins
    }

    fn clear_collection_semantics(&mut self, tree: &mut UiTree, keep_role: bool) {
        for node in self.hidden_headers.drain(..) {
            tree.set_control_hidden(node, false);
        }
        for (node, _) in self.header_targets.drain() {
            clear_header_activation(tree, node);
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

    fn sort_header(&mut self, column: &ColumnKey) -> bool {
        if !self.table.column(column).is_some_and(|def| def.visible) {
            return false;
        }
        let descending = self.table.sort.first().is_some_and(|sort| {
            sort.column == *column && sort.direction == SortDirection::Ascending
        });
        self.table.set_sort(vec![SortColumn {
            column: column.clone(),
            direction: if descending {
                SortDirection::Descending
            } else {
                SortDirection::Ascending
            },
        }]);
        true
    }

    /// Call after dispatch to route the default header's activation and resize gestures.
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
        let Some(column) = tree
            .input_activation()
            .and_then(|node| self.header_targets.get(&node))
            .cloned()
        else {
            return false;
        };
        let handled = !response.suppressed && self.sort_header(&column);
        response.consumed |= handled;
        handled
    }

    /// Call after `UiTree::dispatch`. On primary down, supply the skin's divider node and
    /// its column key, or pass `None` to use the default skin's registered divider.
    /// Subsequent events use the captured divider, even outside its bounds.
    /// Right-pinned columns resize from their left edge. Primary up commits the gesture.
    /// Cancellation restores the starting width while the column remains present.
    pub fn handle_resize_input(
        &mut self,
        tree: &mut UiTree,
        divider: Option<(NodeId, &str)>,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        if let Some(resize) = &self.resize {
            let live_column = self
                .table
                .column(&resize.column)
                .is_some_and(|col| col.visible);
            if !live_column || !self.owns_divider(tree, resize.divider) {
                self.cancel_resize(tree);
            } else if resize.captured(tree) {
                if let InputEvent::PointerMove { id, point, .. } = *event
                    && id == resize.pointer
                    && let Some([x, _]) = tree.layout_point(self.root, point)
                {
                    resize.apply(&mut self.table, x);
                    response.consumed = true;
                    return true;
                }
                return false;
            } else {
                let pointer = resize.pointer;
                let commit = matches!(*event, InputEvent::PointerUp {
                    id, button: PointerButton::Primary, ..
                } if id == pointer && response.target == Some(resize.divider)
                    && tree.pointer_capture(id).is_none());
                if commit && let InputEvent::PointerUp { point, .. } = *event {
                    if let Some([x, _]) = tree.layout_point(self.root, point) {
                        resize.apply(&mut self.table, x);
                    }
                    self.resize = None;
                } else {
                    self.cancel_resize(tree);
                }
                let cancelled = matches!(*event, InputEvent::PointerCancel { id } if id == pointer);
                if commit || cancelled {
                    response.consumed = true;
                    return true;
                }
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
        let Some(col) = self.table.column(column).filter(|col| col.visible) else {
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
            || tree.pointer_capture(id).is_some_and(|capture| {
                capture.target != target
                    || capture.button != PointerButton::Primary
                    || capture.cancel_on_escape
                    || capture.pointer_lock
            })
        {
            return false;
        }
        let resize = Resize {
            pointer: id,
            divider,
            column: col.key.clone(),
            x,
            width: col.size,
            direction: if col.pin == ColumnPin::Right {
                -1.0
            } else {
                1.0
            },
        };
        if !tree.capture_edit_pointer(resize.capture()) {
            return false;
        }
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
        if let Some(resize) = self.resize.take()
            && resize.captured(tree)
        {
            tree.reset_interactive_state(resize.divider);
        }
    }

    fn cancel_resize(&mut self, tree: &mut UiTree) {
        if let Some(resize) = self.rollback_resize()
            && resize.captured(tree)
        {
            tree.reset_interactive_state(resize.divider);
        }
    }

    fn rollback_resize(&mut self) -> Option<Resize> {
        let resize = self.resize.take()?;
        self.table
            .set_column_size(&resize.column, f64::from(resize.width));
        Some(resize)
    }

    fn clear_nodes(
        &mut self,
        tree: &mut UiTree,
        mut change: impl FnMut(&mut UiTree, TableNodeChange<'_>),
    ) {
        self.cells.reconcile(tree, [], |tree, event| {
            change(tree, TableNodeChange::Cell(event))
        });
        self.rows.reconcile(tree, [], |tree, event| {
            change(tree, TableNodeChange::Row(event))
        });
        self.clips.clear();
        self.row_targets.clear();
        self.cell_targets.clear();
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
    rows: Cow<'a, [VisibleRow]>,
    extra_columns: HashMap<RowKey, Vec<VisibleColumn>>,
}

impl<'a> ResidentSlots<'a> {
    fn new(window: &'a TableWindow, pins: Vec<(VisibleRow, VisibleColumn)>) -> Self {
        let mut slots = Self {
            window,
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
            let natural = self
                .window
                .rows
                .binary_search_by_key(&row.index, |row| row.index)
                .is_ok();
            let columns = if natural {
                self.window.columns.as_slice()
            } else {
                &[]
            };
            columns
                .iter()
                .chain(self.extra_columns.get(key).into_iter().flatten())
                .map(move |column| (key, column))
        })
    }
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

fn position_header(
    tree: &mut UiTree,
    window: &TableWindow,
    geometry: &VisibleColumn,
    clip: NodeId,
    column: NodeId,
    divider: NodeId,
) -> Result<(), TreeError> {
    let region = window.column_clip(geometry.pin);
    let start = geometry.x.max(region.start);
    let end = (geometry.x + geometry.width).min(region.end);
    let edge = if geometry.pin == ColumnPin::Right {
        geometry.x
    } else {
        geometry.x + geometry.width - 8.0_f64.min(geometry.width)
    };
    position_inline(tree, clip, start, (end - start).max(0.0))?;
    position_inline(tree, column, geometry.x - start, geometry.width)?;
    position_inline(tree, divider, edge - start, 8.0_f64.min(geometry.width))
}

fn clear_header_activation(tree: &mut UiTree, node: NodeId) {
    tree.set_control_activation(node, false);
    tree.set_control_focus_mode(node, None);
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
    let [left, top, width, height] = rect.map(|value| Length::Px(value as f32));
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
    if (style.position, style.width, style.inset) != (Position::Absolute, width, inset) {
        tree.node_mut(node)?.set_style(style.with(|style| {
            style.position = Position::Absolute;
            style.width = width;
            style.inset = inset;
        }))?;
    }
    Ok(())
}

fn within(tree: &UiTree, node: NodeId, root: NodeId) -> bool {
    successors(Some(node), |&node| tree.parent(node)).any(|node| node == root)
}
