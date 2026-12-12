use fret_core::{
    CollectionTopology, ItemEligibility, NodeEligibility,
    behaviors::{SelectionOp, selection::LinearNavDelegate},
    semantics::Orientation,
};

use crate::EditProposal;

use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OptionItem {
    pub(super) key: RowKey,
    pub(super) value: UiValue,
    pub(super) label: SmolStr,
    pub(super) disabled: bool,
}

pub(super) enum OptionChoice {
    Toggle,
    Extend { fallback_anchor: Option<RowKey> },
}

impl Collection {
    /// The active logical index, including when its row is outside the retained window.
    pub fn active_index(&self) -> Option<usize> {
        self.active
    }

    /// The stable option key at the highlight. Palette entries use [`Self::command_results`].
    pub fn highlighted_key(&self) -> Option<&str> {
        self.highlighted_row_key()?.as_str()
    }

    /// The stable typed key at the displayed highlight.
    pub fn highlighted_row_key(&self) -> Option<&RowKey> {
        Some(&self.items.get(self.active?)?.key)
    }

    /// The typed option key at the highlight.
    pub fn highlighted_value(&self) -> Option<&UiValue> {
        Some(&self.items.get(self.active?)?.value)
    }

    pub(super) fn range_selection(&self) -> bool {
        self.multiple && !self.multi_combobox()
    }

    pub(super) fn replace_items(&mut self, items: Vec<OptionItem>) -> Vec<OptionItem> {
        let previous = std::mem::replace(&mut self.items, items);
        self.indices.clear();
        self.indices.extend(
            self.items
                .iter()
                .enumerate()
                .map(|(index, item)| (item.key.clone(), index)),
        );
        self.active = self
            .active
            .and_then(|index| self.indices.get(&previous.get(index)?.key).copied());
        self.focus
            .retain_cursors(|key| self.indices.contains_key(key));
        self.filter_options();
        self.reveal_after_layout = true;
        previous
    }

    pub(super) fn items_replaced(&mut self, tree: &UiTree, previous: &[OptionItem]) {
        let mut focus = std::mem::take(&mut self.focus);
        focus.retain(|request| self.reveal_index(tree, request).is_some());
        self.focus = focus;
        self.explicit_highlight &= self
            .active
            .is_some_and(|index| self.enabled_live(tree, index));
        if !self.multiple {
            return;
        }
        let order: Vec<_> = previous.iter().map(|item| item.key.clone()).collect();
        let mut selection = std::mem::take(&mut self.selection);
        let mut cursor = self.pending_cursor.take();
        let mut delta = std::mem::take(&mut self.selection_delta);
        let topology = OptionsTopology::new(self, tree);
        repair_selection_endpoints(
            &mut selection,
            &mut cursor,
            &mut delta,
            &KeyOrder::new(&order),
            &topology,
        );
        self.selection = selection;
        self.selection_delta = delta;
        self.pending_cursor = cursor;
        self.selection_stamp = None;
    }

    pub(super) fn replace_external_items(
        &mut self,
        tree: &mut UiTree,
        items: Vec<OptionItem>,
        focus_owner: Option<NodeId>,
        owners: &mut FxHashMap<NodeId, PartOwner>,
    ) {
        let previous_rows: SmallVec<[_; 32]> = self.rows.drain(..).collect();
        let previous = self.replace_items(items);
        let mut reset = SmallVec::<[NodeId; 4]>::new();
        let mut retired = SmallVec::<[NodeId; 32]>::new();
        for mut row in previous_rows {
            if !self.live_row(tree, row) {
                if !self.authored_virtual {
                    owners.remove(&row.node);
                }
                continue;
            }
            let key = previous.get(row.index).map(|item| &item.key);
            let index = key
                .and_then(|key| self.indices.get(key).copied())
                .filter(|&index| self.position(index).is_some());
            if let Some(index) = index {
                row.index = index;
                self.rows.push(row);
                if self.items[index].disabled {
                    reset.push(row.node);
                }
                if let (Some(owner), Some(key)) = (focus_owner, key) {
                    tree.set_logical_focus_item(row.node, owner, key.focus_key(), index);
                }
            } else {
                reset.push(row.node);
                retired.push(row.node);
            }
        }
        tree.reset_interactive_subtrees(reset);
        for node in retired {
            if !self.authored_virtual {
                owners.remove(&node);
            }
            tree.clear_logical_focus_item(node);
            tree.set_control_pointer_focus(node, None);
            tree.set_control_hidden(node, true);
        }
        self.index_rows();
        self.items_replaced(tree, &previous);
    }

    pub(super) fn len(&self) -> usize {
        if self.registered_palette() {
            self.results.len()
        } else {
            self.visible.as_ref().map_or(self.items.len(), Vec::len)
        }
    }

    fn visible_index(&self, position: usize) -> Option<usize> {
        if let Some(visible) = &self.visible {
            visible.get(position).copied()
        } else {
            (position < self.len()).then_some(position)
        }
    }

    pub(super) fn position(&self, index: usize) -> Option<usize> {
        if self.visible.is_some() {
            self.positions.get(&index).copied()
        } else {
            (index < self.len()).then_some(index)
        }
    }

    pub(super) fn selected_index(&self, tree: &UiTree, value: &UiValue) -> Option<usize> {
        if self.kind == ControlKind::Autocomplete
            && let Some(text) = self.free_text.as_deref()
            && value.as_str() == Some(text)
        {
            return None;
        }
        row_keys(value).find_map(|key| self.focus_index(tree, &key))
    }

    pub(super) fn initial_active(&self, tree: &UiTree) -> Option<usize> {
        self.navigate(tree, None, &KeyCode::Home)
    }

    pub(super) fn current_index(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        seat: SeatId,
    ) -> Option<usize> {
        if self.registered_palette() {
            return self.active;
        }
        self.pending_focus_index_for_seat(tree, seat)
            .or_else(|| self.cursor_index(tree, accepted, seat))
    }

    pub(super) fn activation_index(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        seat: SeatId,
    ) -> Option<usize> {
        self.current_index(tree, accepted, seat)
            .filter(|&index| self.eligibility(tree, index).is_selectable())
            .or_else(|| {
                self.active
                    .filter(|&index| self.eligibility(tree, index).is_selectable())
            })
    }

    pub(super) fn cursor_index(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        seat: SeatId,
    ) -> Option<usize> {
        // Keep the keyed navigation origin across eligibility changes.
        // Activation separately requires the cursor row to be eligible.
        self.focus
            .cursor(seat)
            .and_then(|key| self.indices.get(key).copied())
            .or_else(|| self.selected_index(tree, accepted))
            .or_else(|| self.initial_active(tree))
    }

    pub(super) fn move_active(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        key: &KeyCode,
        seat: SeatId,
    ) -> Option<usize> {
        self.navigate(tree, self.current_index(tree, accepted, seat), key)
    }

    pub(super) fn navigate(
        &self,
        tree: &UiTree,
        current: Option<usize>,
        key: &KeyCode,
    ) -> Option<usize> {
        let page_size = self.page_size(tree);
        let mut options = OptionsTopology::new(self, tree);
        if let Some(position) = current.and_then(|index| self.position(index)) {
            match key {
                KeyCode::Arrow(NavDirection::Down) | KeyCode::PageDown => {
                    options.order.start = position
                }
                KeyCode::Arrow(NavDirection::Up) | KeyCode::PageUp => {
                    options.order.end = position + 1
                }
                _ => {}
            }
        }
        if self.registered_palette() {
            let from = current
                .and_then(|index| self.results.get(index))
                .map(|result| &result.action);
            let action = LinearNavDelegate::new(Orientation::Vertical, false, page_size)
                .navigate_key(&options, from, key)?;
            self.command_indices.get(action).copied()
        } else {
            let from = current
                .and_then(|index| self.items.get(index))
                .map(|item| &item.key);
            let key = LinearNavDelegate::new(Orientation::Vertical, false, page_size)
                .navigate_key(&options, from, key)?;
            self.indices.get(key).copied()
        }
    }

    fn page_size(&self, tree: &UiTree) -> usize {
        if self.registered_palette() {
            return self.rows.len().max(1);
        }
        let page = self
            .active
            .and_then(|index| self.bound_node(tree, index))
            .and_then(|row| {
                let height = tree.bounds(row)?.height;
                let viewport = successors(tree.parent(row), |&node| tree.parent(node))
                    .find(|&node| tree.scroll_limit(node)[1] != 0.0)?;
                (height > 0.0).then(|| {
                    (tree
                        .scroll_viewport_rect(viewport)
                        .map_or(0.0, |rect| rect.height)
                        / height)
                        .floor() as usize
                })
            });
        page.unwrap_or(5).max(1)
    }

    pub(super) fn enabled_live(&self, tree: &UiTree, index: usize) -> bool {
        self.eligibility(tree, index).is_focusable()
    }

    pub(super) fn can_choose_option(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        index: usize,
    ) -> bool {
        if self.popup() && !self.open.presented || !self.eligibility(tree, index).is_selectable() {
            return false;
        }
        if let Some(node) = self.bound_node(tree, index) {
            return !self.multi_combobox()
                || tree.can_interact_for_seat(surface, seat, node, Interaction::Edit);
        }
        if !self.external && self.editable() && !self.authored_palette {
            return self.parts.input.is_some_and(|editor| {
                tree.can_interact_for_seat(surface, seat, editor, Interaction::Edit)
            });
        }
        !self.external && !self.authored_palette
    }

    pub(super) fn eligibility(&self, tree: &UiTree, index: usize) -> ItemEligibility {
        let (disabled, action) = if self.registered_palette() {
            let Some(result) = self.results.get(index) else {
                return ItemEligibility::empty();
            };
            (
                result.availability != CommandAvailability::Enabled,
                Some(result.action),
            )
        } else {
            let Some(item) = self.items.get(index) else {
                return ItemEligibility::empty();
            };
            (item.disabled, None)
        };
        // A command can enter the result set before its reusable slot is rebound.
        let node = self.bound_node(tree, index).filter(|node| {
            action.is_none_or(|action| self.result_slots.get(node) == Some(&action))
        });
        let visible = self.position(index).is_some()
            && node.is_none_or(|node| {
                if self.popup() && !self.open.presented {
                    let content = self.content.or(self.parts.content);
                    successors(Some(node), |&node| tree.parent(node))
                        .take_while(|&node| Some(node) != content)
                        .all(|node| tree.eligibility(node).is_a11y_projected())
                } else {
                    NodeEligibility::projects_semantics(tree.semantic_flags(node))
                }
            });
        let enabled = visible
            && !disabled
            && node.is_none_or(|node| !tree.pseudo_state(node).contains(P::DISABLED));
        let mut eligibility = ItemEligibility::EXISTS;
        eligibility.set(ItemEligibility::VISIBLE, visible);
        eligibility.set(
            ItemEligibility::FOCUSABLE | ItemEligibility::SELECTABLE,
            enabled,
        );
        eligibility
    }

    pub(super) fn typeahead_match(&self, tree: &UiTree, current: Option<usize>) -> Option<usize> {
        self.match_typeahead(tree, current, &self.typeahead)
    }

    pub(super) fn match_typeahead(
        &self,
        tree: &UiTree,
        current: Option<usize>,
        buffer: &Typeahead,
    ) -> Option<usize> {
        let topology = OptionsTopology::new(self, tree);
        let from = current
            .and_then(|index| self.items.get(index))
            .map(|item| &item.key);
        let key = buffer.find_key(tree, &topology, from, |key| {
            self.indices
                .get(key)
                .map(|&index| self.items[index].label.as_str())
        })?;
        self.indices.get(key).copied()
    }

    fn proposed_value(
        &mut self,
        tree: &UiTree,
        accepted: &UiValue,
        index: usize,
        seat: SeatId,
        choice: OptionChoice,
    ) -> Option<(UiValue, SeatSelectionCursor<RowKey>)> {
        let item = self.items.get(index)?;
        let key = &item.key;
        let mut selection = std::mem::take(&mut self.selection);
        let mut delta = std::mem::take(&mut self.selection_delta);
        let topology = OptionsTopology::new(self, tree);
        let cursor = selection.cursor(seat).cloned().unwrap_or_default();
        let op = match choice {
            OptionChoice::Toggle => SelectionOp::Toggle,
            OptionChoice::Extend { fallback_anchor } => {
                prepare_range_cursor(&mut selection, seat, &topology, fallback_anchor);
                SelectionOp::Extend
            }
        };
        selection.select(seat, key, op, &topology, &mut delta);
        let proposal = selection.cursor(seat).cloned().unwrap_or_default();
        let value = if self.multi_combobox() {
            // A search can hide selected keys, including keys with no option row at all.
            let keys = accepted.as_list().unwrap_or_default();
            if selection.contains(key) {
                UiValue::List(keys.iter().cloned().chain([item.value.clone()]).collect())
            } else {
                without_key(keys, &item.value)
            }
        } else if self.multiple {
            ordered_selection(&selection, |key| {
                topology
                    .eligibility(key)
                    .is_selectable()
                    .then(|| self.indices[key])
            })
        } else {
            key.to_value()
        };
        selection.set_cursor(seat, cursor);
        self.selection = selection;
        self.selection_delta = delta;
        self.sync_selection(accepted);
        Some((value, proposal))
    }
}

pub(super) struct OptionsTopology<'a> {
    collection: &'a Collection,
    tree: &'a UiTree,
    order: Range<usize>,
}

impl<'a> OptionsTopology<'a> {
    pub(super) fn new(collection: &'a Collection, tree: &'a UiTree) -> Self {
        Self {
            collection,
            tree,
            order: 0..collection.len(),
        }
    }

    fn option_keys(&self, order: Range<usize>) -> impl DoubleEndedIterator<Item = &RowKey> {
        order.filter_map(|position| {
            let index = self.collection.visible_index(position)?;
            Some(&self.collection.items.get(index)?.key)
        })
    }

    fn in_order(&self, index: usize) -> Option<usize> {
        self.order
            .contains(&index)
            .then(|| index - self.order.start)
    }
}

impl CollectionTopology<RowKey> for OptionsTopology<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        self.collection
            .indices
            .get(key)
            .map_or_else(ItemEligibility::empty, |&index| {
                self.collection.eligibility(self.tree, index)
            })
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.option_keys(self.order.clone())
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        self.in_order(
            self.collection
                .position(*self.collection.indices.get(key)?)?,
        )
    }

    fn range<'a>(&'a self, anchor: &RowKey, head: &RowKey) -> impl Iterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        let order = self
            .presentation_index(anchor)
            .zip(self.presentation_index(head))
            .map_or(0..0, |(start, end)| {
                self.order.start + start.min(end)..self.order.start + start.max(end) + 1
            });
        self.option_keys(order)
    }
}

impl CollectionTopology<ActionId> for OptionsTopology<'_> {
    fn eligibility(&self, key: &ActionId) -> ItemEligibility {
        self.collection
            .command_indices
            .get(key)
            .map_or_else(ItemEligibility::empty, |&index| {
                self.collection.eligibility(self.tree, index)
            })
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a ActionId>
    where
        ActionId: 'a,
    {
        self.collection.results[self.order.clone()]
            .iter()
            .map(|result| &result.action)
    }

    fn presentation_index(&self, key: &ActionId) -> Option<usize> {
        self.in_order(*self.collection.command_indices.get(key)?)
    }
}

/// The selection core retains existing endpoints. Range cursors require selectable endpoints.
struct SelectableEndpoints<'a, T>(&'a T);

impl<T: CollectionTopology<RowKey>> CollectionTopology<RowKey> for SelectableEndpoints<'_, T> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        let eligibility = self.0.eligibility(key);
        if eligibility.is_selectable() {
            eligibility
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.0.presentation_order()
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        self.0.presentation_index(key)
    }
}

pub(in crate::runtime) struct KeyOrder<'a> {
    keys: &'a [RowKey],
    indices: FxHashMap<&'a RowKey, usize>,
}

impl<'a> KeyOrder<'a> {
    pub(in crate::runtime) fn new(keys: &'a [RowKey]) -> Self {
        Self {
            keys,
            indices: FxHashMap::default(),
        }
    }
}

impl CollectionTopology<RowKey> for KeyOrder<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        if self.presentation_index(key).is_some() {
            ItemEligibility::all()
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.keys.iter().enumerate().filter_map(|(index, key)| {
            (self.indices.is_empty() || self.indices[key] == index).then_some(key)
        })
    }

    fn presentation_index(&self, key: &RowKey) -> Option<usize> {
        if self.indices.is_empty() {
            self.keys.iter().position(|candidate| candidate == key)
        } else {
            self.indices.get(key).copied()
        }
    }
}

pub(in crate::runtime) fn repair_selection_endpoints(
    selection: &mut SelectionCore<RowKey>,
    pending: &mut Option<(EditKey, SeatSelectionCursor<RowKey>)>,
    delta: &mut SelectionDelta<RowKey>,
    previous: &impl CollectionTopology<RowKey>,
    current: &impl CollectionTopology<RowKey>,
) {
    let current = SelectableEndpoints(current);
    if let Some((edit, cursor)) = pending {
        let accepted = selection.cursor(edit.seat).cloned().unwrap_or_default();
        selection.set_cursor(edit.seat, cursor.clone());
        if let Some(repaired) = selection.reanchor_with_topology(edit.seat, previous, &current) {
            *cursor = repaired;
        }
        selection.set_cursor(edit.seat, accepted);
    }
    selection.retain_with_topology(previous, &current, delta, |_, _| true);
}

pub(in crate::runtime) fn prepare_range_cursor(
    selection: &mut SelectionCore<RowKey>,
    seat: SeatId,
    topology: &impl CollectionTopology<RowKey>,
    fallback: Option<RowKey>,
) {
    let live = SelectableEndpoints(topology);
    if let Some(cursor) = selection.reanchor_with_topology(seat, topology, &live) {
        selection.set_cursor(seat, cursor);
    }
    if selection
        .cursor(seat)
        .and_then(|cursor| cursor.anchor.as_ref())
        .is_none()
        && let Some(anchor) = fallback.filter(|key| live.eligibility(key).is_selectable())
    {
        selection.set_cursor(
            seat,
            SeatSelectionCursor {
                anchor: Some(anchor),
                range_head: None,
            },
        );
    }
}

pub(in crate::runtime) fn sync_selection_readback(
    selection: &mut SelectionCore<RowKey>,
    delta: &mut SelectionDelta<RowKey>,
    keys: impl Iterator<Item = RowKey>,
) {
    let mut keys: SmallVec<[RowKey; 8]> = keys.collect();
    if !keys.spilled() {
        let mut unique = SmallVec::<[RowKey; 8]>::new();
        for key in keys.drain(..) {
            if !unique.contains(&key) {
                unique.push(key);
            }
        }
        selection.select_all(&KeyOrder::new(&unique), delta);
        return;
    }
    let mut topology = KeyOrder::new(&keys);
    for (index, key) in keys.iter().enumerate() {
        topology.indices.entry(key).or_insert(index);
    }
    selection.select_all(&topology, delta);
}

pub(in crate::runtime) fn ordered_selection(
    selection: &SelectionCore<RowKey>,
    rank: impl Fn(&RowKey) -> Option<usize>,
) -> UiValue {
    let mut entries: SmallVec<[_; 8]> = selection
        .iter()
        .filter_map(|key| Some((rank(key)?, key)))
        .collect();
    entries.sort_unstable_by_key(|&(index, _)| index);
    UiValue::List(entries.into_iter().map(|(_, key)| key.to_value()).collect())
}

/// Computes the ordered `select_all` proposal against `topology` without mutating
/// accepted selection state ahead of write acknowledgement.
pub(in crate::runtime) fn propose_select_all(
    selection: &mut SelectionCore<RowKey>,
    delta: &mut SelectionDelta<RowKey>,
    topology: &impl CollectionTopology<RowKey>,
    format: impl FnOnce(&SelectionCore<RowKey>) -> UiValue,
) -> UiValue {
    selection.select_all(topology, delta);
    format(selection)
}

pub(super) fn is_row_key(value: &UiValue) -> bool {
    matches!(value, UiValue::Str(_) | UiValue::I64(_) | UiValue::U64(_))
}

pub(super) fn without_key(keys: &[UiValue], key: &UiValue) -> UiValue {
    UiValue::List(keys.iter().filter(|value| *value != key).cloned().collect())
}

pub(super) fn key_text(value: &UiValue) -> SmolStr {
    match value {
        UiValue::I64(value) => value.to_string().into(),
        UiValue::U64(value) => value.to_string().into(),
        _ => value.as_str().unwrap_or_default().into(),
    }
}

pub(in crate::runtime) fn row_keys(value: &UiValue) -> impl Iterator<Item = RowKey> + '_ {
    let keys = match value {
        UiValue::List(keys) => keys,
        _ => std::slice::from_ref(value),
    };
    keys.iter().filter_map(RowKey::from_value)
}

impl Collection {
    pub(super) fn sync_selection(&mut self, accepted: &UiValue) {
        if self.free_text.as_deref() != accepted.as_str() {
            self.free_text = None;
        }
        sync_selection_readback(
            &mut self.selection,
            &mut self.selection_delta,
            row_keys(accepted).filter(|_| self.free_text.is_none()),
        );
        self.selection_stamp = Some(accepted.clone());
    }

    pub(super) fn selection_writable(&self, tree: &UiTree, control: &ControlState) -> bool {
        control.writable()
            && !(self.multi_combobox()
                && tree
                    .pseudo_state(control.root)
                    .intersects(P::DISABLED | P::READ_ONLY))
    }
}

pub(in crate::runtime) fn same_selection(previous: &UiValue, next: &UiValue) -> bool {
    match (previous, next) {
        (UiValue::List(previous), UiValue::List(next)) => Arc::ptr_eq(previous, next),
        _ => previous == next,
    }
}

impl BaseRuntime {
    pub(super) fn choose_collection_item(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (surface, seat, source): (NodeId, SeatId, ChangeSource),
        id: ControlId,
        index: usize,
        choice: OptionChoice,
    ) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let Behavior::Collection(collection) = &mut control.behavior else {
            return None;
        };
        let input = collection.parts.input;
        let trigger = collection.parts.trigger;
        if !collection.can_choose_option(tree, surface, seat, index) || collection.composing(tree) {
            return None;
        }
        if collection.palette() {
            let frame = self.frame;
            if collection.execution_frame == Some(frame) || collection.palette_close_pending(tree) {
                return None;
            }
            if collection.authored_palette {
                if tree.trigger_for_seat(
                    collection.bound_node(tree, index)?,
                    &fret_core::input::EventKind::Click,
                    source,
                    seat,
                ) {
                    collection.execution_frame = Some(frame);
                    return self.collection_event_key(id, seat);
                }
                return None;
            }
            let content = collection.content?;
            let action = collection.results.get(index)?.action;
            let context = collection
                .embedded_context
                .as_ref()
                .or_else(|| tree.layer_command_context(content, seat))?
                .clone();
            let executed = if collection.embedded {
                tree.execute_command(action, &context, None, source)
            } else if collection.authored_open.is_some() {
                tree.queue_overlay_command(content, action, &context, source)
            } else {
                tree.execute_overlay_command(content, action, &context, None, source)
            };
            if executed {
                collection.execution_frame = Some(frame);
                self.close_collection(tree, id, source);
                return self.collection_event_key(id, seat);
            }
            self.refresh_command_palette(tree, id);
            return None;
        }
        let target = input.or(trigger).unwrap_or(control.root);
        let (value, cursor) =
            collection.proposed_value(tree, &control.value_state.accepted, index, seat, choice)?;
        if collection.kind == ControlKind::Select
            && !collection.multiple
            && value == control.value_state.accepted
        {
            if collection.close_on_select {
                self.close_collection(tree, id, source);
            } else {
                self.highlight(tree, surface, id, index, seat, false);
            }
            return self.collection_event_key(id, seat);
        }
        self.highlight(tree, surface, id, index, seat, false);
        self.submit_collection_value(
            tree,
            store,
            id,
            EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            value,
            Some(cursor),
        )
    }

    pub(super) fn submit_collection_value(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        value: UiValue,
        cursor: Option<SeatSelectionCursor<RowKey>>,
    ) -> Option<EditKey> {
        let EditOrigin {
            target,
            surface,
            seat,
            source,
        } = origin;
        let control = self.state(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
            || self.collection(id).is_some_and(Collection::multi_combobox)
                && (!tree.can_interact_for_seat(surface, seat, control.root, Interaction::Edit)
                    || control.writer_authority(store) == WriterAuthority::ReadOnly)
        {
            return None;
        }
        let reason = match source {
            ChangeSource::Keyboard | ChangeSource::Gamepad => fret_core::ChangeReason::StepKey,
            _ => fret_core::ChangeReason::TriggerToggle,
        };
        let key = self.begin_edit(tree, id, origin, reason)?;
        if let Some(collection) = self.collection_mut(id) {
            collection.submitted_query = Some((key, collection.query_revision));
            if collection.multiple {
                collection.pending_cursor = cursor.map(|cursor| (key, cursor));
            } else if collection.kind == ControlKind::Autocomplete {
                let free_text = value.as_str().filter(|_| cursor.is_none());
                collection.pending_text = Some((key, free_text.map(SmolStr::new)));
            }
        }
        self.preview_edit(
            tree,
            id,
            EditProposal::absolute(value, EditPhase::Commit, reason),
        )?;
        self.submit(tree, store, id)
    }
}

impl BaseRuntime {
    /// Supplies the full ordered model for a virtual collection.
    /// The control must declare a `content` part for the pool and leave its options to the caller.
    /// Returns false for duplicate keys, an incompatible control, or a different tree.
    pub fn set_collection_items(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem>,
    ) -> bool {
        self.replace_collection_items(tree, id, items)
    }

    /// Supplies the ordered model for a virtual collection with typed keys.
    pub fn set_collection_items_by_key(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem<RowKey>>,
    ) -> bool {
        self.replace_collection_items(tree, id, items)
    }

    fn replace_collection_items<Key: Into<RowKey>>(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        items: Vec<CollectionItem<Key>>,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(control) = self.controls.get_mut(id) else {
            return false;
        };
        let Behavior::Collection(collection) = &control.behavior else {
            return false;
        };
        if control.part(CONTENT).is_none()
            || control.part(OPTION).is_some() && !collection.authored_virtual
        {
            return false;
        }
        let focus_owner = collection.editor_owner(control);
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let items: Vec<_> = items
            .into_iter()
            .map(|item| {
                let key: RowKey = item.key.into();
                OptionItem {
                    value: key.to_value(),
                    key,
                    label: item.label,
                    disabled: item.disabled,
                }
            })
            .collect();
        let mut unique = FxHashSet::default();
        if !items
            .iter()
            .all(|item| item.key.as_str() != Some("") && unique.insert(&item.key))
        {
            return false;
        }
        if collection.external && collection.items == items {
            collection.deferred_items = None;
            return true;
        }
        if collection.exiting {
            collection.deferred_items = Some(items);
            return true;
        }
        let first_window = !collection.external;
        collection.external = true;
        if collection.palette() {
            collection.authored_palette = true;
        }
        collection.replace_external_items(tree, items, focus_owner, &mut self.owners);
        if first_window && !collection.popup() {
            collection.active = collection
                .selected_index(tree, &control.value_state.accepted)
                .or_else(|| collection.initial_active(tree));
        }
        self.project(tree, id);
        true
    }
}
