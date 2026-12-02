use std::{collections::HashMap, iter::successors};

use fret_core::{
    InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PointerButton, PointerFilter,
    PointerId, PseudoState, TreeError, UiTree,
    input::{KeyCode, NavDirection, PointerCapture},
    layout::{EdgeInsets, Length, Position},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, ValueKind,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
};
use fret_widgets::virtual_list::{NodePool, PoolChange};

use crate::{CellKey, ColumnKey, ColumnPin, DEFAULT_ROW_HEIGHT, Table, TableRowKey, TableWindow};

const ROW_HEIGHT_PROP: &str = "row-height";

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
                let divider = table
                    .rollback_resize()
                    .filter(|resize| resize.captured(tree));
                reset.extend(divider.map(|resize| resize.divider));
                reset.extend(table.rows.nodes().chain(table.cells.nodes()));
            }
        }
        tree.reset_interactive_subtrees(reset);
        let Some(mounted) = mounted else { return };
        for &id in delta.spawned.iter().chain(&delta.props_changed) {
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
    rows: NodePool<TableRowKey>,
    cells: NodePool<CellKey>,
    pending_cells: Vec<(CellKey, NodeId, Option<CellKey>)>,
    bands: [Option<NodeId>; 2],
    clips: HashMap<NodeId, [Option<NodeId>; 3]>,
    row_targets: HashMap<NodeId, TableRowKey>,
    next_focus: Option<TableRowKey>,
    scroll_request: Option<f64>,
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
            rows: NodePool::default(),
            cells: NodePool::default(),
            pending_cells: Vec::new(),
            bands: [None; 2],
            clips: HashMap::new(),
            row_targets: HashMap::new(),
            next_focus: None,
            scroll_request: None,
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
        let [width, height] = window.viewport;
        let header = window
            .rows
            .iter()
            .find(|row| row.sticky)
            .map_or(0.0, |row| (row.y + row.height).clamp(0.0, height));
        let body = clip_node(
            tree,
            root,
            &mut self.bands[0],
            [0.0, header, width, height - header],
            0,
        )?;
        let sticky = clip_node(tree, root, &mut self.bands[1], [0.0, 0.0, width, header], 1)?;
        let row_bands: HashMap<_, _> = window
            .rows
            .iter()
            .map(|row| (&row.row.key, if row.sticky { sticky } else { body }))
            .collect();
        let mut error = None;
        let cells = window
            .rows
            .iter()
            .filter_map(|row| match &row.row.key {
                TableRowKey::Data(row) => Some(row),
                TableRowKey::Group { .. } => None,
            })
            .flat_map(|row| {
                window.columns.iter().map(move |column| CellKey {
                    row: row.clone(),
                    column: column.key.clone(),
                })
            });
        let pending = &mut self.pending_cells;
        pending.clear();
        self.cells
            .reconcile(tree, cells, |tree, event| match event {
                PoolChange::Bind {
                    key,
                    node,
                    previous,
                } => {
                    if previous.is_some()
                        && let Err(err) = tree.detach_subtree(node)
                    {
                        error = Some(err);
                    }
                    pending.push((key.clone(), node, previous.cloned()));
                }
                PoolChange::Remove { .. } => change(tree, TableNodeChange::Cell(event)),
            });
        if error.is_none() {
            self.rows.reconcile(
                tree,
                window.rows.iter().map(|row| row.row.key.clone()),
                |tree, event| {
                    if let PoolChange::Bind {
                        key,
                        node,
                        previous,
                    } = event
                    {
                        if let Some(&parent) = row_bands.get(key)
                            && let Err(err) = tree.append_child(parent, node)
                        {
                            error = Some(err);
                        }
                        if let Some(previous) = previous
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
            error = self
                .position_nodes(tree, window, body, sticky, header)
                .err();
        }
        let pending = &mut self.pending_cells;
        if error.is_none() {
            // Row callbacks can start an edit on a detached cell before its new binding arrives.
            tree.reset_interactive_subtrees(
                pending
                    .iter()
                    .filter_map(|(_, node, previous)| previous.as_ref().map(|_| *node)),
            );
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
        self.publish_collection_semantics(tree, Some(window.row_count));
        self.row_targets.clear();
        for row in &window.rows {
            if let Some(node) = self.rows.set_item_semantics(
                tree,
                &row.row.key,
                SemanticsRole::Row,
                Some((row.index, window.row_count)),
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
                sem.label
                    .get_or_insert_with(|| row_name(&row.row.key).into());
                if let TableRowKey::Data(key) = &row.row.key {
                    sem.actions.insert(SemanticsActions::ACTIVATE);
                    let selected = self.table.row_selection().contains(key);
                    tree.set_pseudo_state(node, PseudoState::SELECTED, selected);
                } else {
                    sem.actions.remove(SemanticsActions::ACTIVATE);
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
            if let TableRowKey::Data(row) = &row.row.key {
                for column in &window.columns {
                    let key = CellKey {
                        row: row.clone(),
                        column: column.key.clone(),
                    };
                    self.cells.set_item_semantics(
                        tree,
                        &key,
                        SemanticsRole::Cell,
                        Some((column.index, window.column_count)),
                        None,
                    );
                }
            }
        }
        if let Some(node) = self.next_focus.as_ref().and_then(|key| self.rows.get(key)) {
            self.next_focus = None;
            tree.set_focus(Some(node));
        }
        Ok(())
    }

    /// Run before core key dispatch. Only a focused row (not its editors) owns these keys.
    pub fn handle_row_key(
        &mut self,
        tree: &mut UiTree,
        window: &TableWindow,
        event: &InputEvent,
    ) -> bool {
        let InputEvent::KeyDown { stroke, .. } = event else {
            return false;
        };
        let Some(key) = tree
            .focused()
            .and_then(|node| self.row_targets.get(&node))
            .cloned()
        else {
            return false;
        };
        let rows = self.table.row_order();
        let Some(current) = window
            .rows
            .iter()
            .find(|row| row.row.key == key)
            .map(|row| row.index)
        else {
            return false;
        };
        if rows.get(current).is_none_or(|row| row.key != key) {
            return false;
        }
        let next = match stroke.key {
            KeyCode::Arrow(NavDirection::Up) => current.saturating_sub(1),
            KeyCode::Arrow(NavDirection::Down) => (current + 1).min(rows.len() - 1),
            KeyCode::Home => 0,
            KeyCode::End => rows.len() - 1,
            KeyCode::Enter | KeyCode::Space => {
                return match key {
                    TableRowKey::Data(key) => self.table.select_row(
                        &key,
                        stroke.modifiers.shift,
                        tree.shortcut_platform().is_primary(stroke.modifiers),
                    ),
                    TableRowKey::Group { .. } => {
                        let expanded = rows[current].expanded;
                        self.table.set_expanded(key, !expanded)
                    }
                };
            }
            _ => return false,
        };
        let key = rows[next].key.clone();
        if let TableRowKey::Data(row) = &key
            && (!tree.shortcut_platform().is_primary(stroke.modifiers) || stroke.modifiers.shift)
        {
            self.table.select_row(row, stroke.modifiers.shift, false);
        }
        self.scroll_request = self.table.reveal_row(next, window);
        self.next_focus = Some(key);
        true
    }

    /// Feed the result into the next `WindowRequest` before reconciling its nodes.
    pub fn take_scroll_request(&mut self) -> Option<f64> {
        self.scroll_request.take()
    }

    /// Routes the advertised row action without depending on a native accessibility adapter.
    pub fn handle_row_action(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        let Some(key) = self.row_targets.get(&request.target).cloned() else {
            return false;
        };
        if tree.semantics_id(request.target) != request.semantics_id
            || !tree.semantic_action_allowed(surface, request.target, request.action)
        {
            return false;
        }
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
        window: &TableWindow,
        body: NodeId,
        sticky: NodeId,
        header: f64,
    ) -> Result<(), TreeError> {
        self.clips.retain(|row, _| tree.kind(*row).is_some());
        let width = window.viewport[0];
        let regions =
            [ColumnPin::Left, ColumnPin::None, ColumnPin::Right].map(|pin| window.column_clip(pin));
        let occupied = [ColumnPin::Left, ColumnPin::None, ColumnPin::Right]
            .map(|pin| window.columns.iter().any(|column| column.pin == pin));
        for row in &window.rows {
            let node = self.rows.get(&row.row.key).ok_or(TreeError::MissingNode)?;
            let (parent, offset) = if row.sticky {
                (sticky, row.y)
            } else {
                (body, row.y - header)
            };
            attach(tree, parent, node)?;
            position(tree, node, [0.0, offset, width, row.height])?;
            let TableRowKey::Data(row_key) = &row.row.key else {
                continue;
            };
            let slots = self.clips.entry(node).or_default();
            for (index, clip) in regions
                .iter()
                .enumerate()
                .filter(|(index, _)| occupied[*index])
            {
                clip_node(
                    tree,
                    node,
                    &mut slots[index],
                    [clip.start, 0.0, clip.end - clip.start, row.height],
                    0,
                )?;
            }
            for column in &window.columns {
                let index = match column.pin {
                    ColumnPin::Left => 0,
                    ColumnPin::None => 1,
                    ColumnPin::Right => 2,
                };
                let parent = slots[index].ok_or(TreeError::MissingNode)?;
                let key = CellKey {
                    row: row_key.clone(),
                    column: column.key.clone(),
                };
                let cell = self.cells.get(&key).ok_or(TreeError::MissingNode)?;
                attach(tree, parent, cell)?;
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
        }
        Ok(())
    }

    fn publish_collection_semantics(&mut self, tree: &mut UiTree, row_count: Option<usize>) {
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
        let count =
            row_count.unwrap_or_else(|| current.and_then(|sem| sem.size_of_set).unwrap_or(0));
        if current.is_some_and(|sem| sem.role == Table && sem.size_of_set == Some(count)) {
            return;
        }
        let mut sem = current.cloned().unwrap_or_default();
        sem.role = Table;
        sem.size_of_set = Some(count);
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    fn clear_collection_semantics(&mut self, tree: &mut UiTree, keep_role: bool) {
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
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    /// Call after `UiTree::dispatch`. On primary down, supply the skin's divider node and
    /// its column key. Subsequent events use the captured divider, even outside its bounds.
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
            if !live_column || !within(tree, resize.divider, self.root) {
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
        let (Some((divider, column)), Some(target)) = (divider, response.target) else {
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
            || !within(tree, divider, self.root)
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
        self.next_focus = None;
        self.scroll_request = None;
        for band in self.bands.iter_mut().filter_map(Option::take) {
            let _ = tree.remove_subtree(band);
        }
    }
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

fn within(tree: &UiTree, node: NodeId, root: NodeId) -> bool {
    successors(Some(node), |&node| tree.parent(node)).any(|node| node == root)
}
