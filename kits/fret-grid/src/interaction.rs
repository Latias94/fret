use std::{
    collections::{HashMap, HashSet},
    fmt,
    fmt::Write,
    sync::atomic::{AtomicU32, Ordering},
};

use fret_base::{NodePool, NodeSlotToken, VirtualFocus};
use fret_core::{
    DragEffect, DragPreview, DragPreviewContent, FocusMode, NavDirection, NodeId, NodeKind,
    NodeStyle, PseudoState, SeatId, TreeError, TreeId, UiAction, UiTree,
    behaviors::Interaction,
    input::{ControlKeys, DragKindId, DragPayload, DragSession, DropTarget, DropZone, DropZones},
    layout::{EdgeInsets, Length, Position},
    semantics::SemanticsRole,
};

use crate::{
    Cell, Data, Grid, GridError, GridItem, GridPlan, GridSlot, GridTile, Place, PoolChange, RowKey,
    selection::add_selected,
};

pub const GRID_ITEM_DRAG: DragKindId = DragKindId(u32::from_be_bytes(*b"FGRD"));
static NEXT_INSTANCE: AtomicU32 = AtomicU32::new(1);

#[derive(Debug)]
pub(crate) struct Slots {
    instance: u32,
    pool: NodePool<GridSlot>,
    tree: Option<TreeId>,
    parent: Option<NodeId>,
    collection: Option<CollectionRoot>,
    rows: HashMap<usize, NodeId>,
    targets: HashMap<NodeId, GridTile>,
    leases: HashMap<NodeId, NodeSlotToken>,
    drag_mapper: Option<DragPayloadMapper>,
    payloads: HashMap<NodeId, Option<DragPayload>>,
    focus: VirtualFocus<GridSlot>,
    focus_ready: HashMap<SeatId, (u64, NodeSlotToken, Option<u64>)>,
    occupancy_generation: u64,
    occupancies: HashMap<Option<GridSlot>, u64>,
    published_occupancies: HashMap<NodeId, DropOccupancy>,
}

#[derive(Debug)]
struct DropOccupancy {
    slot: Option<GridSlot>,
    generation: u64,
    identity: u64,
}

type PayloadMap = dyn Fn(&GridItem) -> Option<DragPayload> + Send + Sync;

struct DragPayloadMapper(Box<PayloadMap>);

impl fmt::Debug for DragPayloadMapper {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DragPayloadMapper")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct CollectionRoot {
    node: NodeId,
    original_role: SemanticsRole,
    published_role: SemanticsRole,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            pool: NodePool::default(),
            tree: None,
            parent: None,
            collection: None,
            rows: HashMap::new(),
            targets: HashMap::new(),
            leases: HashMap::new(),
            drag_mapper: None,
            payloads: HashMap::new(),
            focus: VirtualFocus::default(),
            focus_ready: HashMap::new(),
            occupancy_generation: 0,
            occupancies: HashMap::new(),
            published_occupancies: HashMap::new(),
        }
    }
}

#[derive(Debug)]
struct ItemMove {
    items: Vec<(RowKey, Place, Place)>,
    swap: bool,
}

struct GroupPayload {
    text: RowKey,
    indices: HashMap<RowKey, u64>,
}

impl Grid {
    /// Supplies drag payloads for item slots at the next `sync_nodes`. A `None` result disables
    /// dragging that item. A changed payload retires any live drag from the item. The mapper can
    /// use project identities carried in the item's data.
    pub fn set_drag_payload_mapper(
        &mut self,
        map: impl Fn(&GridItem) -> Option<DragPayload> + Send + Sync + 'static,
    ) {
        self.slots.drag_mapper = Some(DragPayloadMapper(Box::new(map)));
    }

    /// Restores the grid's default item payloads at the next `sync_nodes`.
    pub fn clear_drag_payload_mapper(&mut self) {
        self.slots.drag_mapper = None;
    }

    pub(crate) fn slot_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.slots.pool.nodes()
    }

    pub(super) fn slot_parent_in(&self, tree: &UiTree) -> Option<NodeId> {
        let parent = self.slots.parent?;
        (self.slots.tree == Some(tree.id()) && tree.kind(parent).is_some()).then_some(parent)
    }

    pub(super) fn resident_item(&self, tree: &UiTree, node: NodeId) -> Option<&RowKey> {
        if !self.slot_contains(tree, self.slot_parent_in(tree)?, node) {
            return None;
        }
        match &self.slots.targets.get(&node)?.slot {
            GridSlot::Item(key) => Some(key),
            _ => None,
        }
    }

    pub fn node(&self, slot: &GridSlot) -> Option<NodeId> {
        self.slots.pool.get(slot)
    }

    /// Reports an external focus ownership transition for a seat.
    pub fn note_focus_ownership_changed(&mut self, seat: SeatId) {
        self.slots.focus.note_focus_ownership_changed(seat);
    }

    /// Reports a transition of the presenting surface, including a window blur.
    pub fn note_surface_presentation_changed(&mut self, surface: NodeId) {
        self.slots.focus.note_surface_presentation_changed(surface);
    }

    /// Reveals the indicated item. Call `sync_nodes`, layout, and then `settle_focus`.
    /// Report external focus and surface transitions while the request is pending.
    pub fn focus_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        key: &str,
    ) -> bool {
        let Some(parent) = self.slot_parent_in(tree) else {
            return false;
        };
        let slot = GridSlot::Item(key.into());
        let Some(cell) = self.cell_of(key) else {
            return false;
        };
        if self.node(&slot).is_some_and(|node| {
            !tree.can_interact_for_seat(surface, seat, node, Interaction::Activate)
        }) {
            return false;
        }
        if tree.focus_mode(parent) == FocusMode::None {
            tree.set_control_focus_mode(parent, Some(FocusMode::Accessibility));
        }
        if !self.slots.focus.request(tree, surface, parent, seat, slot) {
            return false;
        }
        self.slots.focus_ready.remove(&seat);
        if self
            .slots
            .focus
            .first()
            .is_some_and(|request| request.seat == seat)
        {
            self.reveal_cell(cell);
        }
        true
    }

    /// Commits synchronized focus requests once the host has laid out the receiving surface.
    pub fn settle_focus(&mut self, tree: &mut UiTree) {
        let Some(owner) = self.slot_parent_in(tree) else {
            self.slots.focus.clear();
            self.slots.focus_ready.clear();
            return;
        };
        let ready = &mut self.slots.focus_ready;
        let pool = &self.slots.pool;
        let mut settled = Vec::new();
        self.slots.focus.retain(|request| {
            if !request.is_current(tree, owner) {
                return false;
            }
            let Some(&(sequence, token, revision)) = ready.get(&request.seat) else {
                return true;
            };
            if Some(tree.settled_layout_revision()) == revision {
                return true;
            }
            ready.remove(&request.seat);
            if sequence == request.sequence
                && let Some(node) = request.resolve_slot(tree, owner, pool, token)
                && tree.bounds(node).is_some()
                && tree.set_focus_for_seat(request.surface, request.seat, node)
                && let GridSlot::Item(key) = &request.key
            {
                settled.push((request.seat, key.clone()));
            }
            false
        });
        for (seat, key) in settled {
            self.set_cursor_for_seat(seat, key);
        }
        if let Some(request) = self.slots.focus.first() {
            tree.request_anim_frame(request.surface);
        }
        self.publish_collection_semantics(tree, owner);
    }

    fn reveal_pending_focus(&mut self) {
        if let Some(GridSlot::Item(key)) = self.slots.focus.first().map(|request| &request.key)
            && let Some(cell) = self.cell_of(key)
        {
            self.reveal_cell(cell);
        }
    }

    pub(super) fn prune_focus(&mut self) {
        self.slots.focus.retain(|request| matches!(&request.key, GridSlot::Item(key) if self.locations.contains_key(key)));
        self.slots
            .focus_ready
            .retain(|seat, _| self.slots.focus.get(*seat).is_some());
    }

    pub(super) fn cancel_focus(&mut self, seat: SeatId) {
        self.slots.focus.cancel(seat);
        self.slots.focus_ready.remove(&seat);
    }

    pub(super) fn reset_sessions(&mut self) {
        self.slots.focus.clear();
        self.slots.focus_ready.clear();
        self.typeahead.clear();
    }

    /// Reuses nodes for surviving keys and assigns layout and collection metadata to the slots.
    /// `bind` supplies content on each new or recycled slot. Run Fret layout after this call.
    pub fn sync_nodes(
        &mut self,
        tree: &mut UiTree,
        parent: NodeId,
        pins: &[Cell],
        mut bind: impl FnMut(&mut UiTree, PoolChange<'_, GridSlot>),
    ) -> Result<GridPlan, GridError> {
        if tree.kind(parent).is_none() || self.slots.tree.is_some_and(|id| id != tree.id()) {
            return Err(TreeError::MissingNode.into());
        }
        self.slots.focus.retain(|request| {
            self.slots.parent == Some(parent) && request.is_current(tree, parent)
        });
        self.prune_focus();
        let resident_focus: Vec<_> = self
            .slots
            .focus
            .iter()
            .filter_map(|request| Some((request.seat, self.slots.pool.slot_token(&request.key)?)))
            .collect();
        self.reveal_pending_focus();
        let live_pins = self.slots.targets.iter().filter_map(|(&node, tile)| {
            let GridSlot::Item(key) = &tile.slot else {
                return None;
            };
            (self.slots.parent == Some(parent) && tree.drag_source_active(node))
                .then(|| self.cell_of(key))?
        });
        let edit_pins = tree
            .focused_seats()
            .map(|(_, node)| node)
            .chain(tree.pointer_captures().map(|(node, _)| node))
            .filter_map(|node| {
                if self.slots.parent != Some(parent) || !tree.is_text_editing(node) {
                    return None;
                }
                let cell = std::iter::successors(Some(node), |&node| tree.parent(node))
                    .take_while(|&node| node != parent)
                    .find_map(|node| self.resident_item(tree, node))?;
                self.cell_of(cell)
            });
        let focus_pins = self
            .slots
            .focus
            .iter()
            .filter_map(|request| match &request.key {
                GridSlot::Item(key) => self.cell_of(key),
                _ => None,
            });
        let pins = pins
            .iter()
            .copied()
            .chain(live_pins)
            .chain(edit_pins)
            .chain(focus_pins);
        let plan = self.plan_cells(pins);
        if plan
            .tiles
            .iter()
            .any(|tile| !pixel_rect(tile).iter().all(|value| value.is_finite()))
        {
            return Err(GridError::InvalidSize);
        }
        if self.slots.parent != Some(parent) {
            if self.slots.parent.is_some()
                || self
                    .slots
                    .collection
                    .as_ref()
                    .is_some_and(|root| root.node != parent)
            {
                self.detach_nodes(tree, &mut bind);
            }
            self.slots.parent = Some(parent);
        }
        self.slots.tree = Some(tree.id());
        self.recover_recycled_focus(tree, parent, &plan);
        tree.set_control_keys(
            parent,
            ControlKeys::HORIZONTAL
                | ControlKeys::VERTICAL
                | ControlKeys::EDGES
                | ControlKeys::PAGE
                | ControlKeys::SPACE
                | ControlKeys::PRIMARY_SPACE
                | ControlKeys::SELECT_ALL
                | ControlKeys::TYPEAHEAD
                | ControlKeys::ALT_UP
                | ControlKeys::ALT_DOWN,
        );
        let responsive = self.geometry.flow().is_some();
        let previous_occupancies = std::mem::take(&mut self.slots.published_occupancies);
        tree.set_drop_target(
            parent,
            (responsive && self.locations.is_empty()).then(|| drop_target(DropZones::Inside)),
        );
        let group_payload = self
            .slots
            .drag_mapper
            .is_none()
            .then(|| self.group_payload())
            .flatten();
        let mut pool = std::mem::take(&mut self.slots.pool);
        pool.reconcile_revision(
            tree,
            plan.tiles.iter().map(|tile| tile.slot.clone()),
            self.content_revision,
            |tree, change| {
                match &change {
                    PoolChange::Bind {
                        key,
                        node,
                        previous,
                    } if *previous != Some(*key) => {
                        self.slots.payloads.remove(node);
                        let item = matches!(key, GridSlot::Item(_));
                        if let GridSlot::Item(key) = key {
                            self.sync_slot_drag(tree, *node, key, true, group_payload.as_ref());
                        } else {
                            tree.set_drag_source(*node, None);
                        }
                        tree.set_control_activation(*node, item);
                        tree.set_drop_target(
                            *node,
                            Some(drop_target(if responsive && item {
                                DropZones::Horizontal
                            } else {
                                DropZones::Inside
                            })),
                        );
                    }
                    PoolChange::Remove { node, .. } => {
                        self.slots.payloads.remove(node);
                    }
                    PoolChange::Bind { .. } => {}
                }
                bind(tree, change);
            },
        );
        self.slots.pool = pool;
        self.slots.targets.clear();
        self.slots.leases.clear();
        let total = if responsive {
            self.locations.len()
        } else {
            self.lanes()
        };
        let mut order: Vec<_> = plan.tiles.iter().collect();
        let sticky = order.pop_if(
            |tile| matches!(&tile.slot, GridSlot::Header(key) if plan.sticky.as_ref() == Some(key)),
        );
        order.sort_unstable_by_key(|tile| tile.cell);
        order.extend(sticky);
        let mut root_order = Vec::new();
        let mut row_order = Vec::new();
        let mut current_row = None;
        for tile in order {
            let role = match tile.slot {
                GridSlot::Header(_) => SemanticsRole::Text,
                _ if responsive => SemanticsRole::Option,
                _ => SemanticsRole::GridCell,
            };
            let position = (|| {
                let index = if let Some(flow) = self.geometry.flow() {
                    let GridSlot::Item(key) = &tile.slot else {
                        return None;
                    };
                    let Place::Flow { section, index } = *self.locations.get(key)? else {
                        return None;
                    };
                    flow.starts[section].item + index
                } else {
                    tile.cell.column
                };
                Some((index, total))
            })();
            let node = self
                .slots
                .pool
                .set_item_semantics(tree, &tile.slot, role, position, None)
                .ok_or(TreeError::MissingNode)?;
            let occupancy = if responsive {
                tile.slot.clone()
            } else {
                GridSlot::Empty(tile.cell)
            };
            self.publish_drop_occupancy(tree, node, Some(occupancy), &previous_occupancies);
            let mut rect = tile.rect;
            let container = if responsive {
                root_order.push(node);
                parent
            } else {
                if current_row.is_none_or(|(row, _)| row != tile.cell.row) {
                    if let Some((_, row_node)) = current_row {
                        order_children(tree, row_node, &mut row_order)?;
                        row_order.clear();
                    }
                    let row_node = self.matrix_row(tree, parent, tile)?;
                    current_row = Some((tile.cell.row, row_node));
                    root_order.push(row_node);
                }
                row_order.push(node);
                rect.y = 0.0;
                current_row
                    .expect("matrix row is realized before its cells")
                    .1
            };
            tree.append_child(container, node)?;
            set_slot_geometry(tree, node, rect)?;
            if let GridSlot::Item(key) = &tile.slot {
                self.sync_slot_drag(tree, node, key, false, group_payload.as_ref());
            }
            let selected = matches!(&tile.slot, GridSlot::Item(key) if self.selected.contains(key));
            tree.set_pseudo_state(node, PseudoState::SELECTED, selected);
            if let Some(token) = self.slots.pool.slot_token(&tile.slot) {
                self.slots.leases.insert(node, token);
            }
            self.slots.targets.insert(node, tile.clone());
        }
        if let Some((_, row_node)) = current_row {
            order_children(tree, row_node, &mut row_order)?;
        }
        self.slots.rows.retain(|_, row| {
            if tree.children(*row).is_empty() {
                let _ = tree.remove_subtree(*row);
                false
            } else {
                true
            }
        });
        order_children(tree, parent, &mut root_order)?;
        self.publish_drop_occupancy(tree, parent, None, &previous_occupancies);
        self.slots.occupancies = self
            .slots
            .published_occupancies
            .values()
            .map(|occupancy| (occupancy.slot.clone(), occupancy.generation))
            .collect();
        self.slots.focus_ready.clear();
        for request in self.slots.focus.iter() {
            let GridSlot::Item(key) = &request.key else {
                continue;
            };
            if !self.cell_of(key).is_some_and(|cell| {
                plan.visible_rows.contains(&cell.row) && plan.visible_columns.contains(&cell.column)
            }) {
                continue;
            }
            if let Some(token) = self.slots.pool.slot_token(&request.key)
                && let Some(node) = self.slots.pool.resolve_slot(tree, &request.key, token)
            {
                if tree.focus_mode(node) == FocusMode::None {
                    tree.set_control_focus_mode(node, Some(FocusMode::Accessibility));
                }
                let already_laid_out = resident_focus.contains(&(request.seat, token))
                    && tree.bounds(parent).zip(tree.bounds(node)).is_some_and(
                        |(parent, bounds)| {
                            let rect = pixel_rect(&self.slots.targets[&node]);
                            [
                                bounds.x - parent.x,
                                bounds.y - parent.y,
                                bounds.width,
                                bounds.height,
                            ]
                            .into_iter()
                            .zip(rect)
                            .all(|(actual, expected)| (actual - expected).abs() < 0.5)
                        },
                    );
                self.slots.focus_ready.insert(
                    request.seat,
                    (
                        request.sequence,
                        token,
                        (!already_laid_out).then(|| tree.settled_layout_revision()),
                    ),
                );
            }
        }
        self.publish_collection_semantics(tree, parent);
        Ok(plan)
    }

    fn recover_recycled_focus(&mut self, tree: &mut UiTree, parent: NodeId, plan: &GridPlan) {
        let recoveries: Vec<_> =
            tree.focused_seats()
                .filter_map(|(seat, focused)| {
                    let item = std::iter::successors(Some(focused), |&node| tree.parent(node))
                        .take_while(|&node| node != parent)
                        .find_map(|node| self.resident_item(tree, node))?;
                    let stays = self.cell_of(item).is_some_and(|cell| {
                        (plan.rows.contains(&cell.row) && plan.columns.contains(&cell.column))
                            || plan.tiles.iter().any(|tile| {
                                tile.cell == cell && matches!(tile.slot, GridSlot::Item(_))
                            })
                    });
                    (!stays).then(|| {
                        let surface = tree
                            .focus_surface(seat)
                            .unwrap_or_else(|| tree.interaction_root(parent));
                        (seat, surface, item.clone())
                    })
                })
                .collect();
        for (seat, surface, item) in recoveries {
            if tree.set_focus_for_seat(surface, seat, parent)
                && self.cursor_for_seat(seat).is_none()
                && self.locations.contains_key(&item)
            {
                self.set_cursor_for_seat(seat, item);
            }
        }
    }

    fn matrix_row(
        &mut self,
        tree: &mut UiTree,
        parent: NodeId,
        tile: &GridTile,
    ) -> Result<NodeId, TreeError> {
        let row = tile.cell.row;
        let node = self
            .slots
            .rows
            .entry(row)
            .or_insert_with(|| tree.spawn(NodeKind::Box, NodeStyle::default()));
        if tree.kind(*node).is_none() {
            *node = tree.spawn(NodeKind::Box, NodeStyle::default());
        }
        let node = *node;
        tree.append_child(parent, node)?;
        set_slot_geometry(
            tree,
            node,
            crate::GridRect {
                x: 0.0,
                y: tile.rect.y,
                width: self.viewport[0].min(f64::from(f32::MAX)),
                height: tile.rect.height,
            },
        )?;
        publish_semantics(
            tree,
            node,
            SemanticsRole::Row,
            Some(row + 1),
            Some(self.lanes()),
            None,
        );
        Ok(node)
    }

    fn sync_slot_drag(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        key: &RowKey,
        binding: bool,
        group: Option<&GroupPayload>,
    ) {
        let previous = self.slots.payloads.get(&node);
        let mapper = self.slots.drag_mapper.as_ref();
        if !binding
            && mapper.is_none()
            && tree.drag_source_active(node)
            && previous.is_some_and(|payload| {
                payload
                    .as_ref()
                    .is_some_and(|payload| payload.kind == GRID_ITEM_DRAG)
            })
        {
            return;
        }
        let default_payload = || Some(self.payload_for(key, group));
        let payload = mapper.map_or_else(default_payload, |mapper| {
            self.item(key).and_then(|item| (mapper.0)(item))
        });
        if binding || previous != Some(&payload) {
            let initialize_preview = binding || previous.is_some_and(Option::is_none);
            set_slot_drag(tree, node, payload.clone(), initialize_preview);
        }
        if previous != Some(&payload) {
            self.slots.payloads.insert(node, payload);
        }
    }

    /// Detaches the grid from its parent and reports each retired slot to `change`.
    pub fn detach_nodes(
        &mut self,
        tree: &mut UiTree,
        change: impl FnMut(&mut UiTree, PoolChange<'_, GridSlot>),
    ) {
        if self.slots.tree.is_some_and(|id| id != tree.id()) {
            return;
        }
        if let Some(parent) = self.slots.parent.take() {
            tree.set_drop_target(parent, None);
            tree.set_control_keys(parent, ControlKeys::empty());
            tree.set_control_focus_mode(parent, None);
        }
        self.slots.occupancies.clear();
        self.slots.published_occupancies.clear();
        if let Some(root) = self.slots.collection.take()
            && let Some(mut sem) = tree.authored_semantics(root.node).cloned()
        {
            if sem.role == root.published_role {
                sem.role = root.original_role;
            }
            sem.size_of_set = None;
            sem.active_descendant = None;
            sem.multiselectable = false;
            tree.node_mut(root.node)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
        self.slots.pool.reconcile(tree, [], change);
        for (_, row) in self.slots.rows.drain() {
            let _ = tree.remove_subtree(row);
        }
        self.slots.pool = NodePool::default();
        self.slots.tree = None;
        self.slots.targets.clear();
        self.slots.leases.clear();
        self.slots.payloads.clear();
        self.reset_sessions();
    }

    pub(super) fn publish_collection_semantics(&mut self, tree: &mut UiTree, parent: NodeId) {
        let current = tree.authored_semantics(parent);
        let role = current.map_or(SemanticsRole::Auto, |sem| sem.role);
        if tree.kind(parent).is_none()
            || self.slots.parent.is_some_and(|id| id != parent)
            || !matches!(
                role,
                SemanticsRole::Auto | SemanticsRole::ListBox | SemanticsRole::Grid
            )
        {
            return;
        }
        let size = self.collection_size();
        let published_role = if self.geometry.flow().is_some() {
            SemanticsRole::ListBox
        } else {
            SemanticsRole::Grid
        };
        let active = self
            .selection_cursor
            .as_ref()
            .and_then(|key| {
                let slot = GridSlot::Item(key.clone());
                let token = self.slots.pool.slot_token(&slot)?;
                self.slots.pool.resolve_slot(tree, &slot, token)
            })
            .filter(|&node| self.slot_contains(tree, parent, node));
        self.slots.tree = Some(tree.id());
        let root = self.slots.collection.get_or_insert(CollectionRoot {
            node: parent,
            original_role: role,
            published_role,
        });
        root.published_role = published_role;
        publish_semantics(tree, parent, published_role, None, size, active);
    }

    pub(super) fn preserve_collection_role(&mut self, parent: NodeId) {
        if let Some(root) = self
            .slots
            .collection
            .as_mut()
            .filter(|root| root.node == parent)
        {
            root.original_role = root.published_role;
        }
    }

    fn collection_size(&self) -> Option<usize> {
        if self.geometry.flow().is_some() {
            Some(self.locations.len())
        } else {
            Some(self.row_count())
        }
    }

    /// Resolves the item during a local or detached Fret drag without moving it.
    pub fn drag_item(&self, session: &DragSession) -> Option<&GridItem> {
        if !session.is_live() {
            return None;
        }
        let (keys, lead) = self.drag_keys(session.payload())?;
        self.item(keys[lead])
    }

    /// Can be called from the host's `dispatch_input_with_drop` policy for hover and release.
    pub fn allows_drop_from(
        &self,
        source: &Self,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        self.prepare_drop(source, target, payload, zone).is_some()
    }

    /// Applies the accepted `UiAction::DragEnd` from the source surface. `DragDrop` only carries a
    /// physical node and cannot authorize a deferred move. Pass the source grid for transfers
    /// between grids, or `None` for a reorder within this grid.
    /// Responsive items insert before or after the target. Inside inserts after. Headers append
    /// to their section. An empty responsive grid accepts a drop on its root. Matrix transfers
    /// require an empty cell, and local reorders may swap.
    pub fn apply_drop(
        &mut self,
        tree: &UiTree,
        action: &UiAction,
        source: Option<&mut Self>,
    ) -> Result<bool, GridError> {
        let UiAction::DragEnd {
            destination,
            payload,
            ..
        } = action
        else {
            return Ok(false);
        };
        let Some(parent) = self.slot_parent_in(tree) else {
            return Ok(false);
        };
        let target = destination.target;
        let surface = destination.surface.root;
        if !destination.is_valid_in(tree)
            || !tree.can_interact_in(surface, parent, Interaction::Pointer)
            || !tree.can_interact_in(surface, target, Interaction::Pointer)
            || !self.valid_drop_slot(tree, parent, target, destination.zone)
        {
            return Ok(false);
        }
        let origin = source.as_deref().unwrap_or(self);
        let Some(movement) = self.prepare_drop(origin, target, payload, destination.zone) else {
            return Ok(false);
        };
        self.apply_move(movement, source)
    }

    fn apply_move(
        &mut self,
        movement: ItemMove,
        source: Option<&mut Self>,
    ) -> Result<bool, GridError> {
        let ItemMove { items, swap } = movement;
        if let Some(origin) = source {
            let source_edits: Vec<_> = items.iter().map(|(_, from, _)| (*from, -1)).collect();
            let target_edits: Vec<_> = items.iter().map(|(_, _, to)| (*to, 1)).collect();
            let source_geometry = origin.geometry_after_edits(&source_edits)?;
            let target_geometry = self.geometry_after_edits(&target_edits)?;
            let emptied = origin.locations.len() == items.len();
            let filled = self.locations.is_empty();
            origin.change_drop_occupancies(|slot| match slot {
                None => emptied,
                Some(GridSlot::Item(key)) => items.iter().any(|(moved, _, _)| moved == key),
                Some(GridSlot::Empty(cell)) => items
                    .iter()
                    .any(|(_, from, _)| *from == Place::Matrix(*cell)),
                _ => false,
            });
            self.change_drop_occupancies(|slot| match slot {
                None => filled,
                Some(GridSlot::Empty(cell)) => {
                    items.iter().any(|(_, _, to)| *to == Place::Matrix(*cell))
                }
                _ => false,
            });
            let moved = origin.take_items(&items);
            self.put_items(&items, moved);
            for (key, _, _) in &items {
                if origin.selected.contains(key) {
                    add_selected(&mut self.selected, key);
                }
            }
            origin.prune_selection();
            if let Some(geometry) = source_geometry {
                origin.replace_geometry(geometry);
            }
            if let Some(geometry) = target_geometry {
                self.replace_geometry(geometry);
            }
        } else {
            let edits: Vec<_> = items.iter().flat_map(|(_, from, to)| {
                if matches!((from, to), (Place::Flow { section: from, .. }, Place::Flow { section: to, .. }) if from != to) {
                    Some([(*from, -1), (*to, 1)])
                } else {
                    None
                }
            }).flatten().collect();
            let geometry = if edits.is_empty() {
                None
            } else {
                self.geometry_after_edits(&edits)?
            };
            self.change_drop_occupancies(|slot| matches!(slot, Some(GridSlot::Empty(cell)) if items.iter().any(|(_, from, to)| *from == Place::Matrix(*cell) || *to == Place::Matrix(*cell))));
            let moved = self.take_items(&items);
            if swap && let Some(displaced) = self.take_item(items[0].2) {
                self.put_item(items[0].1, displaced);
            }
            self.put_items(&items, moved);
            if let Some(geometry) = geometry {
                self.replace_geometry(geometry);
            }
        }
        Ok(true)
    }

    /// Reorders the active selection one logical step. Hosts can bind a gamepad chord to this
    /// intent; plain directional navigation remains selection movement.
    pub fn reorder_selection(
        &mut self,
        seat: SeatId,
        direction: NavDirection,
    ) -> Result<bool, GridError> {
        let Some(key) = self.cursor_for_seat(seat).cloned() else {
            return Ok(false);
        };
        let mut neighbor = &key;
        let group = self.selected.contains(&key);
        let to = loop {
            let Some(next) = self.neighbor(neighbor, direction, None) else {
                return Ok(false);
            };
            if !group || !self.selected.contains(&next.key) {
                let target = self.locations[&next.key];
                break match target {
                    Place::Flow { section, index } => Place::Flow {
                        section,
                        index: index
                            + usize::from(matches!(
                                direction,
                                NavDirection::Down | NavDirection::Right
                            )),
                    },
                    Place::Matrix(cell) => Place::Matrix(cell),
                };
            }
            neighbor = &next.key;
        };
        let group = self.group_payload();
        let payload = self.payload_for(&key, group.as_ref());
        let Some(movement) = self.prepare_move(self, &payload, to) else {
            return Ok(false);
        };
        let changed = self.apply_move(movement, None)?;
        if let Some(cell) = self.cell_of(&key) {
            self.set_cursor_for_seat(seat, key);
            self.reveal_cell(cell);
        }
        Ok(changed)
    }

    fn valid_drop_slot(
        &self,
        tree: &UiTree,
        parent: NodeId,
        target: NodeId,
        zone: DropZone,
    ) -> bool {
        if target == parent {
            return zone == DropZone::Inside
                && self.geometry.flow().is_some()
                && self.locations.is_empty();
        }
        let Some(tile) = self.slots.targets.get(&target) else {
            return false;
        };
        self.slot_contains(tree, parent, target)
            && self.slots.leases.get(&target).is_some_and(|&token| {
                self.slots.pool.resolve_slot(tree, &tile.slot, token) == Some(target)
            })
            && (zone == DropZone::Inside
                || self.geometry.flow().is_some() && matches!(tile.slot, GridSlot::Item(_)))
    }

    fn slot_contains(&self, tree: &UiTree, parent: NodeId, node: NodeId) -> bool {
        if self.geometry.flow().is_some() {
            tree.parent(node) == Some(parent)
        } else {
            self.slots
                .targets
                .get(&node)
                .and_then(|tile| self.slots.rows.get(&tile.cell.row))
                .is_some_and(|&row| {
                    tree.parent(node) == Some(row) && tree.parent(row) == Some(parent)
                })
        }
    }

    fn drag_keys<'a>(&self, payload: &'a DragPayload) -> Option<(Vec<&'a str>, usize)> {
        let (instance, lead) = match payload.handles.as_slice() {
            [instance] => (*instance, None),
            [instance, lead] => (*instance, Some(usize::try_from(*lead).ok()?)),
            _ => return None,
        };
        if payload.kind != GRID_ITEM_DRAG
            || instance != u64::from(self.slots.instance)
            || payload.effect != DragEffect::Move
        {
            return None;
        }
        let mut text = payload.text.as_deref()?;
        let Some(lead) = lead else {
            return Some((vec![text], 0));
        };
        let mut keys = Vec::new();
        while !text.is_empty() {
            let (length, rest) = text.split_once(':')?;
            let (key, rest) = rest.split_at_checked(length.parse().ok()?)?;
            keys.push(key);
            text = rest;
        }
        (lead < keys.len()).then_some((keys, lead))
    }

    fn group_payload(&self) -> Option<GroupPayload> {
        if self.selected.len() < 2 {
            return None;
        }
        let mut members: Vec<_> = self
            .selected
            .iter()
            .filter_map(|key| Some((*self.locations.get(key)?, key)))
            .collect();
        members.sort_unstable_by_key(|(place, _)| *place);
        let mut text = String::new();
        let indices = members
            .into_iter()
            .enumerate()
            .map(|(index, (_, key))| {
                let _ = write!(&mut text, "{}:{key}", key.len());
                (key.clone(), index as u64)
            })
            .collect();
        Some(GroupPayload {
            text: text.into(),
            indices,
        })
    }

    fn payload_for(&self, key: &RowKey, group: Option<&GroupPayload>) -> DragPayload {
        let mut payload = grid_payload(self.slots.instance, key);
        if let Some(group) = group
            && let Some(&index) = group.indices.get(key)
        {
            payload.text = Some(group.text.clone());
            payload.handles.push(index);
        }
        payload
    }

    fn prepare_drop(
        &self,
        origin: &Self,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> Option<ItemMove> {
        let published = self.slots.published_occupancies.get(&target)?;
        if self.slots.occupancies.get(&published.slot) != Some(&published.generation) {
            return None;
        }
        let local = self.slots.instance == origin.slots.instance;
        let to = self.drop_place(target, zone, local)?;
        if let Some(GridTile {
            slot: GridSlot::Item(target_key),
            ..
        }) = self.slots.targets.get(&target)
            && local
            && origin.drag_keys(payload)?.0.contains(&target_key.as_str())
        {
            return None;
        }
        self.prepare_move(origin, payload, to)
    }

    pub(super) fn change_drop_occupancies(
        &mut self,
        mut changed: impl FnMut(&Option<GridSlot>) -> bool,
    ) {
        self.slots.occupancy_generation += 1;
        for (slot, generation) in &mut self.slots.occupancies {
            if changed(slot) {
                *generation = self.slots.occupancy_generation;
            }
        }
    }

    fn publish_drop_occupancy(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        occupancy: Option<GridSlot>,
        previous: &HashMap<NodeId, DropOccupancy>,
    ) {
        let generation = *self
            .slots
            .occupancies
            .entry(occupancy.clone())
            .or_insert(self.slots.occupancy_generation);
        if previous.get(&node).is_some_and(|old| {
            old.identity == tree.semantics_id(node)
                && (old.slot != occupancy || old.generation != generation)
        }) {
            tree.rotate_semantic_ids(node);
        }
        self.slots.published_occupancies.insert(
            node,
            DropOccupancy {
                slot: occupancy,
                generation,
                identity: tree.semantics_id(node),
            },
        );
    }

    fn prepare_move(
        &self,
        origin: &Self,
        payload: &DragPayload,
        mut to: Place,
    ) -> Option<ItemMove> {
        let (keys, lead) = origin.drag_keys(payload)?;
        let local = self.slots.instance == origin.slots.instance;
        let mut seen = HashSet::new();
        let items: Vec<_> = keys
            .into_iter()
            .map(|key| {
                if !seen.insert(key) || !local && self.locations.contains_key(key) {
                    return None;
                }
                origin.locations.get_key_value(key)
            })
            .collect::<Option<_>>()?;
        if let Place::Flow { section, index } = &mut to
            && local
        {
            let removed_before = items.iter().filter(|(_, place)| {
                matches!(**place, Place::Flow { section: from, index: at } if from == *section && at < *index)
            }).count();
            *index -= removed_before;
        }
        let swap = matches!(to, Place::Matrix(cell) if local && items.len() == 1 && self.item_at(cell).is_some());
        let lead_place = *items.get(lead)?.1;
        let movements: Vec<_> = items
            .iter()
            .copied()
            .enumerate()
            .map(|(offset, (key, &from))| {
                let target = match to {
                    Place::Flow { section, index } => Place::Flow {
                        section,
                        index: index.checked_add(offset)?,
                    },
                    Place::Matrix(cell) if items.len() == 1 => Place::Matrix(cell),
                    Place::Matrix(cell) => {
                        let (Place::Matrix(lead), Place::Matrix(from)) = (lead_place, from) else {
                            return None;
                        };
                        let target = Cell::new(
                            translate_index(from.row, lead.row, cell.row)?,
                            translate_index(from.column, lead.column, cell.column)?,
                        );
                        Place::Matrix(target)
                    }
                };
                if let Place::Matrix(cell) = target
                    && (!self.geometry.contains(cell)
                        || self.item_at(cell).is_some_and(|item| {
                            !swap && (!local || !seen.contains(item.key.as_str()))
                        }))
                {
                    return None;
                }
                Some((key.clone(), from, target))
            })
            .collect::<Option<_>>()?;
        (!local || movements.iter().any(|(_, from, to)| from != to)).then_some(ItemMove {
            items: movements,
            swap,
        })
    }

    fn drop_place(&self, node: NodeId, zone: DropZone, local: bool) -> Option<Place> {
        let tile = self.slots.targets.get(&node);
        match &self.data {
            Data::Flow {
                sections,
                categories,
            } => {
                let (section, index) = if Some(node) == self.slots.parent {
                    if !self.locations.is_empty() {
                        return None;
                    }
                    let section = sections.len().checked_sub(1)?;
                    (section, sections[section].items.len())
                } else {
                    match &tile?.slot {
                        GridSlot::Header(key) => {
                            let section = *categories.get(key)?;
                            (section, sections[section].items.len())
                        }
                        GridSlot::Item(key) => {
                            let Place::Flow { section, index } = *self.locations.get(key)? else {
                                return None;
                            };
                            (section, index + usize::from(zone != DropZone::Before))
                        }
                        GridSlot::Empty(_) => return None,
                    }
                };
                Some(Place::Flow { section, index })
            }
            Data::Matrix(cells) => {
                let GridTile { slot, cell, .. } = tile?;
                let item = cells.get(cell);
                let legal = match slot {
                    GridSlot::Empty(empty) => empty == cell && item.is_none(),
                    GridSlot::Item(key) => local && item.is_some_and(|item| &item.key == key),
                    GridSlot::Header(_) => false,
                };
                (legal && self.geometry.contains(*cell)).then_some(Place::Matrix(*cell))
            }
        }
    }

    pub(super) fn take_item(&mut self, place: Place) -> Option<GridItem> {
        let item = match (&mut self.data, place) {
            (Data::Matrix(cells), Place::Matrix(cell)) => cells.remove(&cell)?,
            (Data::Flow { sections, .. }, Place::Flow { section, index }) => {
                let items = &mut sections.get_mut(section)?.items;
                if index >= items.len() {
                    return None;
                }
                let item = items.remove(index);
                reindex(&mut self.locations, section, items, index);
                item
            }
            _ => return None,
        };
        self.locations.remove(&item.key);
        if let Place::Matrix(cell) = place {
            self.change_drop_occupancies(
                |slot| matches!(slot, Some(GridSlot::Empty(target)) if *target == cell),
            );
        }
        Some(item)
    }

    fn take_items(&mut self, moves: &[(RowKey, Place, Place)]) -> HashMap<RowKey, GridItem> {
        match &mut self.data {
            Data::Matrix(cells) => moves
                .iter()
                .filter_map(|(key, from, _)| {
                    let Place::Matrix(cell) = from else {
                        return None;
                    };
                    self.locations.remove(key);
                    cells.remove(cell).map(|item| (key.clone(), item))
                })
                .collect(),
            Data::Flow { sections, .. } => {
                let moving: HashSet<_> = moves.iter().map(|(key, _, _)| key).collect();
                let mut touched = HashMap::new();
                for (key, from, _) in moves {
                    self.locations.remove(key);
                    if let Place::Flow { section, index } = *from {
                        let first = touched.entry(section).or_insert(index);
                        *first = (*first).min(index);
                    }
                }
                let mut moved = HashMap::with_capacity(moves.len());
                for (section, first) in touched {
                    let items = &mut sections[section].items;
                    moved.extend(
                        items
                            .extract_if(first.., |item| moving.contains(&item.key))
                            .map(|item| (item.key.clone(), item)),
                    );
                    reindex(&mut self.locations, section, items, first);
                }
                moved
            }
        }
    }

    fn put_items(
        &mut self,
        moves: &[(RowKey, Place, Place)],
        mut moved: HashMap<RowKey, GridItem>,
    ) {
        if let Place::Flow { section, index } = moves[0].2
            && let Data::Flow { sections, .. } = &mut self.data
        {
            let items = &mut sections[section].items;
            items.splice(
                index..index,
                moves.iter().filter_map(|(key, _, _)| moved.remove(key)),
            );
            reindex(&mut self.locations, section, items, index);
        } else {
            for (key, _, to) in moves {
                if let Some(item) = moved.remove(key) {
                    self.put_item(*to, item);
                }
            }
        }
    }

    fn put_item(&mut self, place: Place, item: GridItem) {
        match (&mut self.data, place) {
            (Data::Matrix(cells), Place::Matrix(cell)) => {
                self.locations.insert(item.key.clone(), place);
                cells.insert(cell, item);
            }
            (Data::Flow { sections, .. }, Place::Flow { section, index }) => {
                let items = &mut sections[section].items;
                items.insert(index, item);
                reindex(&mut self.locations, section, items, index);
            }
            _ => unreachable!("drop placement is validated against the destination layout"),
        }
    }
}

fn translate_index(index: usize, origin: usize, target: usize) -> Option<usize> {
    if index < origin {
        target.checked_sub(origin - index)
    } else {
        target.checked_add(index - origin)
    }
}

fn reindex(
    locations: &mut HashMap<RowKey, Place>,
    section: usize,
    items: &[GridItem],
    start: usize,
) {
    for (index, item) in items.iter().enumerate().skip(start) {
        locations.insert(item.key.clone(), Place::Flow { section, index });
    }
}

fn grid_payload(instance: u32, key: &RowKey) -> DragPayload {
    DragPayload {
        text: Some(key.clone()),
        ..DragPayload::new(GRID_ITEM_DRAG, u64::from(instance))
    }
}

fn set_slot_drag(
    tree: &mut UiTree,
    node: NodeId,
    payload: Option<DragPayload>,
    initialize_preview: bool,
) {
    let set_preview = initialize_preview && payload.is_some();
    tree.set_drag_source(node, payload);
    if set_preview {
        let mut preview = DragPreview::default();
        if let DragPreviewContent::Node { kind, .. } = &mut preview.content {
            *kind = Some(NodeKind::Box);
        }
        let _ = tree.set_drag_preview(node, Some(preview));
    }
}

fn drop_target(zones: DropZones) -> DropTarget {
    DropTarget {
        accepts: [GRID_ITEM_DRAG].into_iter().collect(),
        zones,
        allow_ui_descendant: false,
    }
}

fn order_children(
    tree: &mut UiTree,
    parent: NodeId,
    ordered: &mut Vec<NodeId>,
) -> Result<(), TreeError> {
    let children = tree.children(parent);
    if children.starts_with(ordered) {
        return Ok(());
    }
    if ordered.len() != children.len() {
        let managed: std::collections::HashSet<_> = ordered.iter().copied().collect();
        ordered.extend(
            children
                .iter()
                .copied()
                .filter(|node| !managed.contains(node)),
        );
    }
    tree.reorder_children(parent, ordered)
}

fn pixel_rect(tile: &GridTile) -> [f32; 4] {
    rect_pixels(tile.rect)
}

fn rect_pixels(rect: crate::GridRect) -> [f32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| value as f32)
}

fn publish_semantics(
    tree: &mut UiTree,
    node: NodeId,
    role: SemanticsRole,
    position: Option<usize>,
    count: Option<usize>,
    active: Option<NodeId>,
) {
    let current = tree.authored_semantics(node);
    let multiselectable = matches!(role, SemanticsRole::Grid | SemanticsRole::ListBox);
    if current.is_some_and(|sem| {
        (
            sem.role,
            sem.position_in_set,
            sem.size_of_set,
            sem.active_descendant,
            sem.multiselectable,
        ) == (role, position, count, active, multiselectable)
    }) {
        return;
    }
    let mut sem = current.cloned().unwrap_or_default();
    sem.role = role;
    sem.position_in_set = position;
    sem.size_of_set = count;
    sem.active_descendant = active;
    sem.multiselectable = multiselectable;
    tree.node_mut(node)
        .and_then(|mut node| node.set_semantics(Some(sem)))
        .unwrap_or_default();
}

fn set_slot_geometry(
    tree: &mut UiTree,
    node: NodeId,
    rect: crate::GridRect,
) -> Result<(), TreeError> {
    let [x, y, width, height] = rect_pixels(rect).map(Length::Px);
    let inset = EdgeInsets {
        left: Some(x),
        top: y,
        ..Default::default()
    };
    let style = tree.style(node).ok_or(TreeError::MissingNode)?;
    if (style.position, style.inset, style.width, style.height)
        != (Position::Absolute, inset, width, height)
    {
        let mut style = style.clone();
        style.position = Position::Absolute;
        style.inset = inset;
        style.width = width;
        style.height = height;
        tree.node_mut(node)
            .and_then(|mut node| node.set_style(style))?;
    }
    Ok(())
}
