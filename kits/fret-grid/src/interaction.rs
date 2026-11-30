use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
};

use fret_core::{
    NodeId, PseudoState, TreeError, UiAction, UiTree,
    input::{DragKindId, DragPayload, DragSession, DropTarget, DropZone},
    layout::{EdgeInsets, Length, Position},
    semantics::SemanticsRole,
};
use fret_widgets::virtual_list::NodePool;

use crate::{
    Cell, Data, Grid, GridError, GridItem, GridPlan, GridSlot, GridTile, Place, PoolChange,
};

pub const GRID_ITEM_DRAG: DragKindId = DragKindId(u32::from_be_bytes(*b"FGRD"));
static NEXT_INSTANCE: AtomicU32 = AtomicU32::new(1);

#[derive(Debug)]
pub(crate) struct Slots {
    instance: u32,
    pool: NodePool<GridSlot>,
    parent: Option<NodeId>,
    collection: Option<CollectionRoot>,
    targets: HashMap<NodeId, GridTile>,
}

#[derive(Debug)]
struct CollectionRoot {
    node: NodeId,
    defaulted_role: bool,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed),
            pool: NodePool::default(),
            parent: None,
            collection: None,
            targets: HashMap::new(),
        }
    }
}

#[derive(Debug)]
struct ItemMove {
    key: u32,
    from: Place,
    to: Place,
    swap: bool,
}

impl Grid {
    pub(crate) fn slot_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.slots.pool.nodes()
    }

    pub fn node(&self, slot: GridSlot) -> Option<NodeId> {
        self.slots.pool.get(&slot)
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
        if tree.kind(parent).is_none() {
            return Err(TreeError::MissingNode.into());
        }
        let plan = self.plan(pins);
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
        self.publish_collection_semantics(tree, parent);
        let responsive = self.geometry.flow.is_some();
        tree.set_drop_target(
            parent,
            (responsive && self.locations.is_empty()).then(|| drop_target(false)),
        );
        let instance = self.slots.instance;
        let mut attach_error = None;
        self.slots.pool.reconcile(
            tree,
            plan.tiles.iter().map(|tile| tile.slot),
            |tree, change| {
                if let PoolChange::Bind { key, node, .. } = &change {
                    if let Err(error) = tree.append_child(parent, *node) {
                        attach_error = Some(error);
                        return;
                    }
                    let key = **key;
                    let payload = match key {
                        GridSlot::Item(key) => Some(DragPayload {
                            kind: GRID_ITEM_DRAG,
                            handle: drag_handle(instance, key),
                            text: None,
                        }),
                        _ => None,
                    };
                    tree.set_drag_source(*node, payload);
                    tree.set_drop_target(
                        *node,
                        Some(drop_target(responsive && matches!(key, GridSlot::Item(_)))),
                    );
                }
                bind(tree, change);
            },
        );
        if let Some(error) = attach_error {
            self.detach_nodes(tree, bind);
            return Err(error.into());
        }

        self.slots.targets.clear();
        let lanes = self.lanes();
        let total = self.collection_size();
        for &tile in &plan.tiles {
            let role = match tile.slot {
                GridSlot::Header(_) => SemanticsRole::Text,
                GridSlot::Item(_) | GridSlot::Empty(_) => SemanticsRole::Option,
            };
            let position = total.and_then(|total| {
                let index = if let Some(flow) = &self.geometry.flow {
                    let GridSlot::Item(key) = tile.slot else {
                        return None;
                    };
                    let Place::Flow { section, index } = *self.locations.get(&key)? else {
                        return None;
                    };
                    flow.starts[section].item + index
                } else {
                    tile.cell.row * lanes + tile.cell.column
                };
                Some((index, total))
            });
            let node = self
                .slots
                .pool
                .set_item_semantics(tree, &tile.slot, role, position, None)
                .ok_or(TreeError::MissingNode)?;
            set_slot_geometry(tree, node, &tile)?;
            let selected = matches!(tile.slot, GridSlot::Item(key) if self.selected.contains(&key));
            tree.set_pseudo_state(node, PseudoState::SELECTED, selected);
            self.slots.targets.insert(node, tile);
        }
        if let Some(node) = plan.sticky.and_then(|key| self.node(GridSlot::Header(key)))
            && tree.children(parent).last() != Some(&node)
        {
            let mut children: Vec<_> = tree
                .children(parent)
                .iter()
                .copied()
                .filter(|&child| child != node)
                .collect();
            children.push(node);
            tree.reorder_children(parent, &children)?;
        }
        Ok(plan)
    }

    /// Detaches the grid from its parent and reports each retired slot to `change`.
    pub fn detach_nodes(
        &mut self,
        tree: &mut UiTree,
        change: impl FnMut(&mut UiTree, PoolChange<'_, GridSlot>),
    ) {
        if let Some(parent) = self.slots.parent.take() {
            tree.set_drop_target(parent, None);
        }
        if let Some(root) = self.slots.collection.take()
            && let Some(mut sem) = tree.authored_semantics(root.node).cloned()
        {
            if root.defaulted_role && sem.role == SemanticsRole::ListBox {
                sem.role = SemanticsRole::Auto;
            }
            sem.size_of_set = None;
            tree.node_mut(root.node)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
        self.slots.pool.reconcile(tree, [], change);
        self.slots.targets.clear();
    }

    pub(super) fn publish_collection_semantics(&mut self, tree: &mut UiTree, parent: NodeId) {
        let current = tree.authored_semantics(parent);
        let role = current.map_or(SemanticsRole::Auto, |sem| sem.role);
        if tree.kind(parent).is_none()
            || self.slots.parent.is_some_and(|id| id != parent)
            || !matches!(role, SemanticsRole::Auto | SemanticsRole::ListBox)
        {
            return;
        }
        let size = self.collection_size();
        let root = self.slots.collection.get_or_insert(CollectionRoot {
            node: parent,
            defaulted_role: false,
        });
        root.defaulted_role |= role == SemanticsRole::Auto;
        if current.is_some_and(|sem| sem.role == SemanticsRole::ListBox && sem.size_of_set == size)
        {
            return;
        }
        let mut sem = current.cloned().unwrap_or_default();
        sem.role = SemanticsRole::ListBox;
        sem.size_of_set = size;
        tree.node_mut(parent)
            .and_then(|mut node| node.set_semantics(Some(sem)))
            .unwrap_or_default();
    }

    pub(super) fn preserve_collection_role(&mut self, parent: NodeId) {
        if let Some(root) = self
            .slots
            .collection
            .as_mut()
            .filter(|root| root.node == parent)
        {
            root.defaulted_role = false;
        }
    }

    fn collection_size(&self) -> Option<usize> {
        if self.geometry.flow.is_some() {
            Some(self.locations.len())
        } else {
            self.row_count().checked_mul(self.lanes())
        }
    }

    /// Resolves the item during a local or detached Fret drag without moving it.
    pub fn drag_item(&self, session: &DragSession) -> Option<&GridItem> {
        self.item(self.drag_key(session.payload())?)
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

    /// Applies a successful Fret drop action before the next slot reconciliation. Pass the source
    /// grid for transfers between grids, or `None` for a reorder within this grid.
    /// Responsive items insert before or after the target. Inside inserts after. Headers append
    /// to their section. An empty responsive grid accepts a drop on its root. Matrix transfers
    /// require an empty cell, and local reorders may swap.
    pub fn apply_drop(
        &mut self,
        tree: &UiTree,
        action: &UiAction,
        source: Option<&mut Self>,
    ) -> Result<bool, GridError> {
        let UiAction::DragDrop {
            source: source_node,
            target,
            payload,
            zone,
            ..
        } = action
        else {
            return Ok(false);
        };
        if tree.kind(*target).is_none()
            || (Some(*target) != self.slots.parent && tree.parent(*target) != self.slots.parent)
            || (source.is_none() && source_node.is_none())
        {
            return Ok(false);
        }
        let origin = source.as_deref().unwrap_or(self);
        let Some(movement) = self.prepare_drop(origin, *target, payload, *zone) else {
            return Ok(false);
        };
        if source_node.is_some_and(|node| origin.node(GridSlot::Item(movement.key)) != Some(node)) {
            return Ok(false);
        }
        let ItemMove {
            key,
            from,
            to,
            swap,
        } = movement;
        if source.is_none() && from == to {
            return Ok(false);
        }
        if let Some(origin) = source {
            let source_geometry = origin.geometry_after_edits(&[(from, -1)])?;
            let target_geometry = self.geometry_after_edits(&[(to, 1)])?;
            let Some(item) = origin.take_item(from) else {
                return Ok(false);
            };
            self.put_item(to, item);
            if origin.selected.remove(&key) {
                self.selected.insert(key);
            }
            if let Some(geometry) = source_geometry {
                origin.replace_geometry(geometry);
            }
            if let Some(geometry) = target_geometry {
                self.replace_geometry(geometry);
            }
        } else {
            let geometry = match (from, to) {
                (Place::Flow { section: a, .. }, Place::Flow { section: b, .. }) if a != b => {
                    self.geometry_after_edits(&[(from, -1), (to, 1)])?
                }
                _ => None,
            };
            let Some(item) = self.take_item(from) else {
                return Ok(false);
            };
            if swap && let Some(displaced) = self.take_item(to) {
                self.put_item(from, displaced);
            }
            self.put_item(to, item);
            if let Some(geometry) = geometry {
                self.replace_geometry(geometry);
            }
        }
        Ok(true)
    }

    fn drag_key(&self, payload: &DragPayload) -> Option<u32> {
        (payload.kind == GRID_ITEM_DRAG && payload.handle >> 32 == u64::from(self.slots.instance))
            .then_some(payload.handle as u32)
    }

    fn prepare_drop(
        &self,
        origin: &Self,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> Option<ItemMove> {
        let key = origin.drag_key(payload)?;
        let from = *origin.locations.get(&key)?;
        let local = self.slots.instance == origin.slots.instance;
        if !local && self.locations.contains_key(&key) {
            return None;
        }
        let mut to = self.drop_place(target, zone, local)?;
        if local
            && let (
                Place::Flow { section, index },
                Place::Flow {
                    section: target_section,
                    index: target_index,
                },
            ) = (from, &mut to)
            && section == *target_section
            && index < *target_index
        {
            *target_index -= 1;
        }
        if local && from == to {
            return None;
        }
        let swap = matches!(to, Place::Matrix(cell) if local && self.item_at(cell).is_some());
        Some(ItemMove {
            key,
            from,
            to,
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
                    match tile?.slot {
                        GridSlot::Header(key) => {
                            let section = *categories.get(&key)?;
                            (section, sections[section].items.len())
                        }
                        GridSlot::Item(key) => {
                            let Place::Flow { section, index } = *self.locations.get(&key)? else {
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
                let GridTile { slot, cell, .. } = *tile?;
                let item = cells.get(&cell);
                let legal = match slot {
                    GridSlot::Empty(empty) => empty == cell && item.is_none(),
                    GridSlot::Item(key) => local && item.is_some_and(|item| item.key == key),
                    GridSlot::Header(_) => false,
                };
                (legal && self.geometry.contains(cell)).then_some(Place::Matrix(cell))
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
        Some(item)
    }

    fn put_item(&mut self, place: Place, item: GridItem) {
        match (&mut self.data, place) {
            (Data::Matrix(cells), Place::Matrix(cell)) => {
                self.locations.insert(item.key, place);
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

fn reindex(locations: &mut HashMap<u32, Place>, section: usize, items: &[GridItem], start: usize) {
    for (index, item) in items.iter().enumerate().skip(start) {
        locations.insert(item.key, Place::Flow { section, index });
    }
}

fn drag_handle(instance: u32, key: u32) -> u64 {
    (u64::from(instance) << 32) | u64::from(key)
}

fn drop_target(vertical_zones: bool) -> DropTarget {
    DropTarget {
        accepts: [GRID_ITEM_DRAG].into_iter().collect(),
        vertical_zones,
    }
}

fn pixel_rect(tile: &GridTile) -> [f32; 4] {
    let rect = tile.rect;
    [rect.x, rect.y, rect.width, rect.height].map(|value| value as f32)
}

fn set_slot_geometry(tree: &mut UiTree, node: NodeId, tile: &GridTile) -> Result<(), TreeError> {
    let [x, y, width, height] = pixel_rect(tile).map(Length::Px);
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
