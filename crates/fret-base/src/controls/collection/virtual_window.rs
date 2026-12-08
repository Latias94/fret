use std::hash::Hash;

use fret_data::{
    VirtualRowPool, VirtualRowPoolError,
    patch::{MountedBlueprint, VirtualAdapterError, VirtualWindowSnapshot},
};

use crate::virtual_axis::{VirtualFocusOutcome, VirtualFocusRequest};

use super::*;

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Row {
    pub(super) node: NodeId,
    pub(super) occupant: Option<OccupantId>,
    pub(super) index: usize,
    pub(super) label: Option<NodeId>,
    pub(super) shortcut: Option<NodeId>,
    pub(super) reason: Option<NodeId>,
}

impl Collection {
    /// Logical item index to reveal in a caller-owned virtual window.
    /// The request is consumed when the window binds that item to a live row.
    pub fn pending_focus_index(&self, tree: &UiTree) -> Option<usize> {
        self.next_reveal(tree).map(|(_, index)| index)
    }

    /// Stable logical key the window owner should realize before keyboard activation.
    pub fn pending_reveal_key(&self, tree: &UiTree) -> Option<&str> {
        self.pending_reveal_row_key(tree)?.as_str()
    }

    /// Typed logical key the window owner should realize next.
    pub fn pending_reveal_row_key(&self, tree: &UiTree) -> Option<&RowKey> {
        let (seat, _) = self.next_reveal(tree)?;
        self.pending_reveal_row_key_for_seat(tree, seat)
    }

    /// Logical index awaiting realization for this seat.
    pub fn pending_focus_index_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<usize> {
        self.reveal_index(tree, self.focus.get(seat)?)
    }

    pub(super) fn reveal_index(
        &self,
        tree: &UiTree,
        request: &VirtualFocusRequest<RowKey>,
    ) -> Option<usize> {
        if !request.is_current(tree, request.owner())
            || self.popup() && !self.presented_on(tree, request.surface)
        {
            return None;
        }
        self.focus_index(tree, &request.key)
    }

    /// Stable logical key awaiting realization for this seat.
    pub fn pending_reveal_key_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<&str> {
        self.pending_reveal_row_key_for_seat(tree, seat)?.as_str()
    }

    /// Typed logical key awaiting realization for this seat.
    pub fn pending_reveal_row_key_for_seat(&self, tree: &UiTree, seat: SeatId) -> Option<&RowKey> {
        self.pending_focus_index_for_seat(tree, seat)?;
        Some(&self.focus.get(seat)?.key)
    }

    fn next_reveal(&self, tree: &UiTree) -> Option<(SeatId, usize)> {
        self.focus
            .iter()
            .filter_map(|request| Some((request.seat, self.reveal_index(tree, request)?)))
            .min_by_key(|&(seat, _)| seat)
    }

    pub(super) fn row_index(&self, row: Row) -> usize {
        if self.registered_palette() {
            self.result_offset + row.index
        } else {
            row.index
        }
    }

    pub(super) fn live_row(&self, tree: &UiTree, row: Row) -> bool {
        row.occupant
            .is_some_and(|occupant| occupant.is_live_in(tree))
            && (!self.external
                || if self.authored_virtual {
                    self.content
                        .is_some_and(|content| within(tree, row.node, content))
                } else {
                    tree.parent(row.node) == self.content
                })
    }

    pub(super) fn active_node(&self, tree: &UiTree) -> Option<NodeId> {
        self.active
            .and_then(|index| self.eligible_bound_node(tree, index))
    }

    pub(super) fn eligible_bound_node(&self, tree: &UiTree, index: usize) -> Option<NodeId> {
        self.enabled_live(tree, index).then_some(())?;
        let node = self.bound_node(tree, index)?;
        (!tree.semantic_flags(node).contains(F::HIDDEN)).then_some(node)
    }

    pub(super) fn sync_row_visibility(&self, tree: &mut UiTree) {
        if self.registered_palette() {
            return;
        }
        for &row in &self.rows {
            if self.live_row(tree, row) {
                let visible = self.position(self.row_index(row)).is_some();
                tree.set_control_hidden(row.node, !visible);
            }
        }
    }

    pub(super) fn bound_node(&self, tree: &UiTree, index: usize) -> Option<NodeId> {
        let row = *self.mounted.get(&index)?;
        self.live_row(tree, row).then_some(row.node)
    }

    pub(super) fn index_rows(&mut self) {
        self.mounted.clear();
        self.row_nodes.clear();
        for offset in 0..self.rows.len() {
            let row = self.rows[offset];
            let index = self.row_index(row);
            self.mounted.insert(index, row);
            self.row_nodes.insert(row.node, index);
        }
    }

    pub(super) fn focus_index(&self, tree: &UiTree, key: &RowKey) -> Option<usize> {
        let index = *self.indices.get(key)?;
        self.enabled_live(tree, index).then_some(index)
    }

    fn presented_on(&self, tree: &UiTree, surface: NodeId) -> bool {
        self.open.presented
            && self.content.is_some_and(|content| {
                if self.embedded {
                    tree.interaction_root(content) == surface
                } else {
                    tree.layer_surface(content) == Some(surface)
                }
            })
    }

    fn item_focus_outcome(
        &self,
        tree: &UiTree,
        request: &VirtualFocusRequest<RowKey>,
    ) -> VirtualFocusOutcome<usize> {
        let Some(index) = self.reveal_index(tree, request) else {
            return VirtualFocusOutcome::Rejected;
        };
        let candidate = match self.mounted.get(&index) {
            Some(&row) if self.live_row(tree, row) => row.occupant,
            Some(_) => return VirtualFocusOutcome::Rejected,
            None => None,
        };
        match request.resolve_candidate(tree, candidate) {
            VirtualFocusOutcome::Pending => VirtualFocusOutcome::Pending,
            VirtualFocusOutcome::Ready(_) => VirtualFocusOutcome::Ready(index),
            VirtualFocusOutcome::Rejected => VirtualFocusOutcome::Rejected,
        }
    }
}

impl BaseRuntime {
    /// Stages an authored collection window with its current keyboard targets pinned.
    /// Include the pinned row payloads in `snapshot`; mount admission checks the complete window.
    pub fn stage_collection_window(
        &self,
        tree: &UiTree,
        mount: &mut MountedBlueprint,
        id: ControlId,
        adapter: &str,
        snapshot: VirtualWindowSnapshot,
    ) -> Result<bool, VirtualAdapterError> {
        let Some(collection) = self.collection(id) else {
            return Ok(false);
        };
        let control = &self.controls[id];
        if self.owner.is_none_or(|owner| owner.0 != tree.id())
            || !self.control_owned_by(id, mount.root_instance())
        {
            return Ok(false);
        }
        let mut pins = SmallVec::<[_; 4]>::new();
        if let Some(owner) = collection.editor_owner(control) {
            let seats = tree
                .focused_seats()
                .filter_map(|(seat, focus)| (focus == owner).then_some(seat));
            let presented =
                (collection.editable() && collection.open.presented).then_some(SeatId::PRIMARY);
            let mut seen = SmallVec::<[SeatId; 4]>::new();
            for seat in seats.chain(presented) {
                if seen.contains(&seat) {
                    continue;
                }
                seen.push(seat);
                let index = collection
                    .focus
                    .cursor(seat)
                    .and_then(|key| collection.focus_index(tree, key))
                    .or_else(|| {
                        (collection.focus_seat.unwrap_or(SeatId::PRIMARY) == seat)
                            .then_some(collection.active)
                            .flatten()
                    })
                    .or_else(|| collection.cursor_index(tree, control.accepted_value(), seat));

                let Some(row) = index.and_then(|index| collection.eligible_bound_node(tree, index))
                else {
                    continue;
                };
                let Some(lease) = mount.virtual_row_lease_for_node(tree, row) else {
                    continue;
                };
                if let Some(pin) = mount.lease_virtual_row_key(
                    tree,
                    lease.occupant().node,
                    adapter,
                    snapshot.revision().generation,
                )? {
                    pins.push(pin);
                }
            }
        }
        mount.set_virtual_adapter(adapter, snapshot.pin_keys(pins))?;
        Ok(true)
    }

    pub(in crate::runtime) fn restore_collection_item(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        request: fret_core::behaviors::LogicalFocusRestore,
    ) {
        let Some(collection) = self.collection(id) else {
            return;
        };
        if collection
            .pending_focus_index_for_seat(tree, request.seat)
            .is_some()
        {
            return;
        }
        let index = RowKey::from_focus_key(request.key.as_str())
            .and_then(|key| collection.focus_index(tree, &key))
            .or_else(|| {
                let start = request.previous_index.min(collection.items.len());
                (start..collection.items.len())
                    .chain((0..start).rev())
                    .find(|&index| collection.enabled_live(tree, index))
            });
        if let Some(key) = index
            .and_then(|index| collection.items.get(index))
            .map(|item| item.key.clone())
        {
            self.focus_collection_item_by_key(tree, request.surface, id, &key, request.seat);
        }
    }

    pub(in crate::runtime) fn schedule_collection_reveal(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
    ) {
        let Some(collection) = self.collection_mut(id) else {
            return;
        };
        if std::mem::take(&mut collection.reveal_after_layout)
            && collection.open.presented
            && let Some(content) = collection.content
            && let Some(node) = collection.active_node(tree)
        {
            tree.reveal_after_layout(content, node);
        }
    }

    pub(super) fn highlight(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        index: usize,
        seat: SeatId,
        reveal: bool,
    ) {
        let Some(collection) = self.collection_mut(id) else {
            return;
        };
        if reveal && collection.external && collection.bound_node(tree, index).is_none() {
            if let Some(key) = collection.items.get(index).map(|item| item.key.clone()) {
                self.focus_collection_item_by_key(tree, surface, id, &key, seat);
            }
            return;
        }
        let mut cursor_changed = false;
        if let Some(item) = collection.items.get(index)
            && collection.focus.cursor(seat) != Some(&item.key)
        {
            collection.focus.set_cursor(seat, item.key.clone());
            cursor_changed = true;
        }
        let previous = collection.active;
        collection.focus.cancel(seat);
        collection.active = Some(index);
        collection.explicit_highlight =
            reveal || collection.explicit_highlight && previous == Some(index);
        if collection.registered_palette() && collection.fit_command_window(true) {
            self.project(tree, id);
        } else if (previous != Some(index) || cursor_changed)
            && let (Some(projector), Some(control), Some(collection)) =
                (&self.projector, self.controls.get(id), self.collection(id))
        {
            if previous != Some(index) {
                let owner = collection.editor_owner(control);
                for index in previous.into_iter().chain([index]) {
                    if let Some(&row) = collection.mounted.get(&index)
                        && collection.live_row(tree, row)
                    {
                        collection.project_row(projector, tree, control, owner, row);
                    }
                }
            }
            collection.project_owner(projector, tree, control);
        }
        if reveal
            && let Some(collection) = self.collection(id)
            && let Some(node) = collection.active_node(tree)
        {
            if let Some(content) = collection.content
                && (collection.reveal_after_layout || tree.has_pending_layer_reveal(content))
            {
                tree.reveal_after_layout(content, node);
            } else {
                let _ = tree.scroll_into_view(surface, node);
            }
        }
    }
}

impl Collection {
    pub(super) fn leave_focus(&mut self, tree: &UiTree, owner: NodeId, seat: SeatId) {
        self.focus.cancel(seat);
        self.focus.remove_cursor(seat);
        if self.focus_seat == Some(seat) {
            self.focus_seat = tree.focused_seats().find_map(|(other, focus)| {
                (other != seat && within(tree, focus, owner)).then_some(other)
            });
            if self.focus_seat.is_none() {
                self.clear_focus();
            }
        }
    }

    pub(super) fn clear_focus(&mut self) {
        self.active = None;
        self.keyboard_hover = None;
        self.focus.clear();
        self.focus.clear_cursors();
        self.focus_seat = None;
        self.explicit_highlight = false;
        self.typeahead.clear();
    }
}

impl BaseRuntime {
    /// Focuses the keyboard owner of a virtual Listbox or an open virtual Select.
    /// For an offscreen item, use [`Collection::pending_focus_index`] to scroll the model
    /// before submitting the next window to [`Self::reconcile_collection_window`].
    pub fn focus_collection_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        self.focus_collection_item_by_key(tree, surface, id, &RowKey::from(key), seat)
    }

    /// Requests a typed logical key for a seat and publishes its highlight when bound.
    pub fn focus_collection_item_by_key(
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
        let Some(collection) = self.collection(id).filter(|collection| collection.external) else {
            return false;
        };
        let Some(index) = collection.focus_index(tree, key) else {
            return false;
        };
        if collection.popup() && !collection.presented_on(tree, surface) {
            return false;
        }
        let Some(owner) = collection.editor_owner(&self.controls[id]) else {
            return false;
        };
        let collection = self.collection_mut(id).expect("attached collection");
        if !collection
            .focus
            .request(tree, surface, owner, seat, key.clone())
        {
            return false;
        }
        collection.focus_seat.get_or_insert(seat);
        let request = collection.focus.get(seat).expect("requested focus");
        match collection.item_focus_outcome(tree, request) {
            VirtualFocusOutcome::Ready(_) => self.highlight(tree, surface, id, index, seat, true),
            VirtualFocusOutcome::Pending => tree.request_anim_frame(surface),
            VirtualFocusOutcome::Rejected => {
                collection.focus.cancel(seat);
                return false;
            }
        }
        true
    }

    /// Realizes logical indices in display order using a caller-owned fixed-topology pool.
    /// Each slice supplies the template's fields, in the pool's field order. The pool and
    /// control must share the same tree, store and `content` container across calls.
    /// Reserve capacity for rows with eligible edits or pointer captures outside the window.
    /// Returns false if the model or a requested logical index is missing.
    pub fn reconcile_collection_window<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<SmolStr>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
    ) -> Result<bool, VirtualRowPoolError> {
        self.realize_collection_window(tree, store, id, pool, rows, |key| {
            key.as_str().map(SmolStr::new)
        })
    }

    /// Realizes a window using a pool keyed by the same typed keys as the collection.
    pub fn reconcile_collection_window_by_key<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<RowKey>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
    ) -> Result<bool, VirtualRowPoolError> {
        self.realize_collection_window(tree, store, id, pool, rows, |key| Some(key.clone()))
    }

    fn realize_collection_window<'values, Key: Clone + Eq + Hash>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        pool: &mut VirtualRowPool<Key>,
        rows: impl IntoIterator<Item = (usize, &'values [UiValue])>,
        pool_key: impl Fn(&RowKey) -> Option<Key>,
    ) -> Result<bool, VirtualRowPoolError> {
        if !self.owns(tree, store) {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        let Some(collection) = self
            .collection(id)
            .filter(|collection| collection.external && !collection.authored_virtual)
        else {
            return Ok(false);
        };
        let Some(content) = collection.content else {
            return Ok(false);
        };
        if collection.exiting && tree.pseudo_state(content).contains(P::EXITING) {
            return Ok(true);
        }
        if collection.exiting {
            self.sync_collection(tree, id);
        }
        let collection = self.collection(id).expect("attached collection");
        let mut pinned = SmallVec::<[_; 4]>::new();
        let mut window = SmallVec::<[_; 32]>::new();
        for (index, values) in rows {
            let Some(item) = collection.items.get(index) else {
                return Ok(false);
            };
            let Some(key) = pool_key(&item.key) else {
                return Ok(false);
            };
            window.push((key, index, values));
        }
        let editor = tree.focused().filter(|&node| {
            (tree.is_text_editing(node) || tree.marked_range_utf16(node).is_some())
                && tree
                    .focus_surface(SeatId::PRIMARY)
                    .is_some_and(|surface| tree.can_interact_in(surface, node, Interaction::Edit))
        });
        let edits = self.active_edits.iter().filter_map(|&id| {
            let control = self.controls.get(id)?;
            let draft = control.draft.as_ref()?;
            (draft.matches_nodes(tree, control.root)
                && tree.can_interact_for_seat(
                    draft.surface.root,
                    draft.key.seat,
                    draft.target,
                    Interaction::Edit,
                ))
            .then_some(draft.target)
        });
        let captures = tree
            .eligible_pointer_captures()
            .map(|capture| capture.target);
        let targets: SmallVec<[_; 4]> = editor
            .into_iter()
            .chain(edits)
            .chain(captures)
            .filter(|&node| within(tree, node, content))
            .collect();
        if !targets.is_empty() {
            for &row in &collection.rows {
                let Some(item) = collection.items.get(row.index) else {
                    continue;
                };
                let Some(key) = pool_key(&item.key) else {
                    continue;
                };
                if targets.iter().any(|&node| within(tree, node, row.node))
                    && collection.focus_index(tree, &item.key) == Some(row.index)
                    && collection.live_row(tree, row)
                    && pool
                        .row_mount(&key)
                        .is_some_and(|mount| mount.root() == row.node)
                    && !window.iter().any(|(existing, _, _)| existing == &key)
                {
                    let paths = pool
                        .row_field_paths(&key)
                        .ok_or(VirtualRowPoolError::Detached)?;
                    let values: SmallVec<[UiValue; 4]> = paths
                        .iter()
                        .map(|&path| store.get(path).cloned().unwrap_or_default())
                        .collect();
                    pinned.push((key, row.index, values));
                }
            }
        }
        window.extend(
            pinned
                .iter()
                .map(|(key, index, values)| (key.clone(), *index, values.as_slice())),
        );
        pool.reconcile_authoritative(
            tree,
            store,
            content,
            window.iter().map(|(key, _, values)| (key.clone(), *values)),
        )?;
        let focus_owner = self
            .collection(id)
            .and_then(|collection| collection.editor_owner(&self.controls[id]));
        let collection = self.collection_mut(id).expect("attached collection");
        let previous = std::mem::take(&mut collection.rows);
        collection.rows.reserve(window.len());
        for (key, index, _) in window {
            if let Some(mount) = pool.row_mount(&key) {
                let node = mount.root();
                if let Some(owner) = focus_owner {
                    tree.set_logical_focus_item(
                        node,
                        owner,
                        collection.items[index].key.focus_key(),
                        index,
                    );
                }
                collection.rows.push(Row {
                    node,
                    occupant: tree.occupant_id(node),
                    index,
                    ..Default::default()
                });
            }
        }
        let owner = PartOwner {
            control: id,
            part: OPTION,
        };
        let active: SmallVec<[NodeId; 32]> = collection.rows.iter().map(|row| row.node).collect();
        let live: rustc_hash::FxHashSet<_> = active.iter().copied().collect();
        collection.index_rows();
        for row in previous.into_iter().filter(|row| !live.contains(&row.node)) {
            tree.clear_logical_focus_item(row.node);
            self.owners.remove(&row.node);
            tree.set_control_pointer_focus(row.node, None);
            if let Some(projector) = &self.projector {
                projector.clear(tree, row.node);
            }
        }
        self.owners
            .extend(active.into_iter().map(|node| (node, owner)));
        self.project(tree, id);
        self.settle_collection_reveals(tree, store, id);
        self.settle_logical_focus(tree);
        Ok(true)
    }

    pub(in crate::runtime) fn settle_collection_reveals(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        let Some(collection) = self.collection(id) else {
            return;
        };
        let mut seats: SmallVec<[_; 2]> = collection
            .focus
            .iter()
            .map(|request| request.seat)
            .collect();
        seats.sort_unstable();
        for seat in seats {
            let collection = self.collection_mut(id).expect("attached collection");
            let Some(request) = collection.focus.get(seat) else {
                continue;
            };
            let index = match collection.item_focus_outcome(tree, request) {
                VirtualFocusOutcome::Pending => continue,
                VirtualFocusOutcome::Ready(index) => index,
                VirtualFocusOutcome::Rejected => {
                    collection.focus.cancel(seat);
                    continue;
                }
            };
            let request = collection.focus.take(seat).expect("ready focus");
            let surface = request.surface;
            self.highlight(tree, surface, id, index, seat, true);
            if let Some(range) = request.range {
                self.choose_collection_item(
                    tree,
                    store,
                    surface,
                    seat,
                    range.source,
                    id,
                    index,
                    OptionChoice::Extend {
                        fallback_anchor: range.fallback_anchor,
                    },
                );
            }
        }
    }
}
