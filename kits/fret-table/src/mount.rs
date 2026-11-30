use std::{collections::HashMap, iter::successors};

use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, TreeError, UiTree,
    input::PointerCapture, layout::Length, semantics::SemanticsRole,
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
            if let Some(mut sem) = tree.authored_semantics(root).cloned() {
                if table.defaulted_role && !keep_role && sem.role == SemanticsRole::Table {
                    sem.role = SemanticsRole::Auto;
                }
                sem.size_of_set = None;
                tree.node_mut(root)
                    .and_then(|mut node| node.set_semantics(Some(sem)))
                    .unwrap_or_default();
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
    defaulted_role: bool,
    rows: NodePool<TableRowKey>,
    cells: NodePool<CellKey>,
    pending_cells: Vec<(CellKey, NodeId, Option<CellKey>)>,
    resize: Option<Resize>,
}

impl MountedTable {
    fn new(root: NodeId) -> Self {
        Self {
            table: Table::default(),
            root,
            authored_row_height: DEFAULT_ROW_HEIGHT,
            defaulted_role: false,
            rows: NodePool::default(),
            cells: NodePool::default(),
            pending_cells: Vec::new(),
            resize: None,
        }
    }

    pub fn row_node(&self, key: &TableRowKey) -> Option<NodeId> {
        self.rows.get(key)
    }

    pub fn cell_node(&self, key: &CellKey) -> Option<NodeId> {
        self.cells.get(key)
    }

    /// Reconciles the window's row nodes under the custom tag and its cells under each data row.
    /// Group headers are full-width row slots. The callback may bind content and subscriptions.
    /// Recycled cells move to their new row before they receive a bind notification.
    /// The skin positions all slots from `window`, including rows and cells whose keys survived.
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
                    if let PoolChange::Bind { node, .. } = event
                        && let Err(err) = tree.append_child(root, node)
                    {
                        error = Some(err);
                    }
                    change(tree, TableNodeChange::Row(event));
                },
            );
        }
        if error.is_none() {
            // Row callbacks can start an edit on a detached cell before its new binding arrives.
            tree.reset_interactive_subtrees(
                pending
                    .iter()
                    .filter_map(|(_, node, previous)| previous.as_ref().map(|_| *node)),
            );
            for (key, node, previous) in pending.drain(..) {
                let result = self
                    .rows
                    .get(&TableRowKey::Data(key.row.clone()))
                    .ok_or(TreeError::MissingNode)
                    .and_then(|parent| tree.append_child(parent, node));
                if let Err(err) = result {
                    error = Some(err);
                    break;
                }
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
        for row in &window.rows {
            self.rows.set_item_semantics(
                tree,
                &row.row.key,
                SemanticsRole::Row,
                Some((row.index, window.row_count)),
                Some(window.column_count),
            );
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
        Ok(())
    }

    fn publish_collection_semantics(&mut self, tree: &mut UiTree, row_count: Option<usize>) {
        let current = tree.authored_semantics(self.root);
        let role = current.map_or(SemanticsRole::Auto, |sem| sem.role);
        if !matches!(role, SemanticsRole::Auto | SemanticsRole::Table) {
            return;
        }
        let count =
            row_count.unwrap_or_else(|| current.and_then(|sem| sem.size_of_set).unwrap_or(0));
        if current
            .is_some_and(|sem| sem.role == SemanticsRole::Table && sem.size_of_set == Some(count))
        {
            return;
        }
        let mut sem = current.cloned().unwrap_or_default();
        sem.role = SemanticsRole::Table;
        sem.size_of_set = Some(count);
        tree.node_mut(self.root)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
        self.defaulted_role |= role == SemanticsRole::Auto;
    }

    /// Call after `UiTree::dispatch_input`. On primary down, supply the skin's divider node and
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
                if let InputEvent::PointerMove {
                    id, point: [x, _], ..
                } = *event
                    && id == resize.pointer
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
                if commit && let InputEvent::PointerUp { point: [x, _], .. } = *event {
                    resize.apply(&mut self.table, x);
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
            point: [x, _],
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
        if !x.is_finite()
            || !within(tree, target, divider)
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
        if !tree.capture_pointer(resize.capture()) {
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
    }
}

fn within(tree: &UiTree, node: NodeId, root: NodeId) -> bool {
    successors(Some(node), |&node| tree.parent(node)).any(|node| node == root)
}
