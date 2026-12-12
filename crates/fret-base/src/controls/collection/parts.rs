use crate::runtime::layers::interactive_modal_close;

use super::*;

#[derive(Debug, Default)]
pub(super) struct CollectionParts {
    pub(super) input: Option<NodeId>,
    pub(super) trigger: Option<NodeId>,
    pub(super) content: Option<NodeId>,
    pub(super) results: Option<NodeId>,
    pub(super) empty: Option<NodeId>,
    pub(super) value_label: Option<NodeId>,
    pub(super) close: Option<NodeId>,
}

impl BaseRuntime {
    pub(in crate::runtime) fn configure_collection_parts(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: crate::runtime::ControlMount<'_>,
        id: ControlId,
    ) {
        if let Some(request) = self
            .collection(id)
            .and_then(|collection| collection.open_request.as_ref())
            && let Some(receipt) = store.edit_settlement_for(request.root, request.origin.key)
        {
            self.settle_collection_open_request(
                tree,
                receipt.occupant,
                receipt.tx,
                receipt.outcome,
            );
        }
        let open_port = self
            .collection(id)
            .filter(|collection| collection.popup())
            .map(|_| {
                let root = self.controls[id].root;
                let port = ValuePort::resolve_live_mount(tree, store, mount, root, id, VISIBILITY);
                let writer = port.writer_authority(store);
                (port, writer)
            });
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let mut parts = CollectionParts::default();
        for binding in &control.parts {
            let slot = match binding.owner.part {
                INPUT => &mut parts.input,
                TRIGGER => &mut parts.trigger,
                CONTENT => &mut parts.content,
                RESULTS => &mut parts.results,
                EMPTY => &mut parts.empty,
                VALUE_LABEL => &mut parts.value_label,
                CLOSE => &mut parts.close,
                _ => continue,
            };
            slot.get_or_insert(binding.node);
        }
        collection.parts = parts;
        if collection.kind == ControlKind::Combobox {
            let owner = PartOwner {
                control: id,
                part: CHIP_REMOVE,
            };
            collection
                .chip_removals
                .retain(|node, _| self.owners.get(node) == Some(&owner));
            for binding in control.parts.iter().filter(|part| part.owner == owner) {
                let node = binding.node;
                let key = mount
                    .active_prop(store, node, "item-key")
                    .or_else(|| {
                        let chip = successors(tree.parent(node), |&node| tree.parent(node))
                            .take_while(|&node| node != control.root)
                            .find(|ancestor| {
                                self.owners
                                    .get(ancestor)
                                    .is_some_and(|part| part.control == id && part.part == CHIP)
                            })?;
                        mount.active_prop(store, chip, "item-key")
                    })
                    .as_ref()
                    .and_then(RowKey::from_value);
                if collection.chip_removals.get(&node) == key.as_ref() {
                    continue;
                }
                if collection.chip_removals.remove(&node).is_some() {
                    tree.reset_interactive_state(node);
                    let _ = tree.retire_occupant(node);
                }
                if let Some(key) = key {
                    collection.chip_removals.insert(node, key);
                }
            }
        }
        if let Some((port, writer)) = open_port {
            // Optional two-way bindings can have a destination before their first value.
            if matches!(port, ValuePort::TwoWay { .. }) && collection.authored_open.is_none() {
                collection.authored_open = Some(false);
            }
            if collection.open_port.as_ref() != Some(&port) || collection.open_writer != writer {
                collection.open_writer_generation =
                    collection.open_writer_generation.wrapping_add(1);
            }
            collection.open_port = Some(port);
            collection.open_writer = writer;
        }
        if collection.palette() {
            collection.palette_dismiss = collection.parts.content.is_some_and(|content| {
                mount
                    .request_route(tree, store, content, &EventKind::Dismiss)
                    .is_some()
            });
            collection.palette_close = collection
                .parts
                .content
                .zip(collection.parts.close)
                .is_some_and(|(content, close)| {
                    mount
                        .request_route(tree, store, close, &EventKind::Click)
                        .is_some()
                        && interactive_modal_close(tree, close, content)
                });
        }
        collection.authored_virtual |= control.parts.iter().any(|part| {
            part.owner.part == OPTION && mount.virtual_row_lease_for_node(tree, part.node).is_some()
        });
        if collection.external && !collection.authored_virtual {
            return;
        }
        let was_authored_palette = collection.authored_palette;
        if collection.palette() && !collection.external {
            collection.authored_palette =
                control.parts.iter().any(|part| {
                    part.owner.part == OPTION
                        && mount.active_prop(store, part.node, "item-key").is_some()
                }) || mount.active_prop(store, control.root, "authored-results")
                    == Some(UiValue::Bool(true));
        }
        let boundary = collection
            .parts
            .content
            .filter(|_| collection.popup())
            .unwrap_or(control.root);
        let focus_owner = match collection.kind {
            ControlKind::Listbox => Some(control.root),
            ControlKind::Select => collection.parts.trigger,
            _ => collection.parts.input,
        };
        let mut items = Vec::new();
        let mut rows = Vec::new();
        let mut keys = FxHashSet::default();
        let mut authored_keys = FxHashMap::default();
        for binding in control
            .parts
            .iter()
            .filter(|part| part.owner.part == OPTION)
        {
            let node = binding.node;
            if !within(tree, node, boundary) {
                tree.set_control_hidden(node, true);
                continue;
            }
            let index = rows.len();
            let mut row = Row {
                node,
                occupant: tree.occupant_id(node),
                index,
                ..Default::default()
            };
            if collection.external {
                let Some(lease) = mount.virtual_row_lease_for_node(tree, node) else {
                    continue;
                };
                let Some(fret_data::patch::VirtualItemKey::Row(key)) =
                    mount.virtual_item_key(tree, lease.occupant().node)
                else {
                    continue;
                };
                let key = match key {
                    fret_data::ValueKey::Str(key) => RowKey::from(key.as_ref()),
                    fret_data::ValueKey::I64(key) => RowKey::from(*key),
                    fret_data::ValueKey::U64(key) => RowKey::from(*key),
                    _ => continue,
                };
                let Some(&index) = collection
                    .indices
                    .get(&key)
                    .filter(|_| keys.insert(key.clone()))
                else {
                    tree.set_control_hidden(node, true);
                    continue;
                };
                row.index = index;
                if let Some(owner) = focus_owner {
                    tree.set_logical_focus_item(node, owner, key.focus_key(), index);
                }
            } else if !collection.registered_palette() {
                let value = mount
                    .active_prop(store, node, "item-key")
                    .filter(is_row_key)
                    .or_else(|| mount.active_prop(store, node, "key"))
                    .or_else(|| tree.key(node).map(UiValue::from));
                let Some((key, value)) = value
                    .and_then(|value| Some((RowKey::from_value(&value)?, value)))
                    .filter(|(key, _)| key.as_str() != Some("") && keys.insert(key.clone()))
                else {
                    tree.set_control_hidden(node, true);
                    continue;
                };
                let label = tree
                    .authored_semantics(node)
                    .and_then(|semantics| semantics.label.clone())
                    .or_else(|| text_label(tree, node))
                    .unwrap_or_else(|| key_text(&value));
                authored_keys.insert(node, key.clone());
                items.push(OptionItem {
                    key,
                    value,
                    label,
                    disabled: false,
                });
            }
            rows.push(row);
        }
        let replaced: SmallVec<[NodeId; 4]> = collection
            .authored_keys
            .iter()
            .filter_map(|(&node, previous)| {
                (!collection.authored_virtual
                    && mount.is_live_node(node)
                    && self
                        .owners
                        .get(&node)
                        .is_some_and(|owner| owner.control == id)
                    && authored_keys.get(&node) != Some(previous))
                .then_some(node)
            })
            .collect();
        tree.reset_interactive_subtrees(replaced.iter().copied());
        for node in replaced {
            let _ = tree.retire_occupant(node);
            if let Some(row) = rows.iter_mut().find(|row| row.node == node) {
                row.occupant = tree.occupant_id(node);
            }
        }
        collection.authored_keys = authored_keys;
        let row_index: FxHashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.node, index))
            .collect();
        for row in &collection.rows {
            if !row_index.contains_key(&row.node)
                && self
                    .owners
                    .get(&row.node)
                    .is_none_or(|owner| owner.control == id)
            {
                tree.set_control_pointer_focus(row.node, None);
            }
        }
        for part in control.parts.iter().filter(|binding| {
            matches!(
                binding.owner.part,
                OPTION_LABEL | SHORTCUT | DISABLED_REASON
            )
        }) {
            let Some(index) = successors(tree.parent(part.node), |&node| tree.parent(node))
                .take_while(|&node| node != control.root)
                .find_map(|node| row_index.get(&node).copied())
            else {
                continue;
            };
            let row = &mut rows[index];
            match part.owner.part {
                OPTION_LABEL => {
                    row.label = Some(part.node);
                    if let Some(item) = items.get_mut(index)
                        && tree
                            .authored_semantics(row.node)
                            .is_none_or(|semantics| semantics.label.is_none())
                        && let Some(label) = text_label(tree, part.node)
                    {
                        item.label = label;
                    }
                }
                SHORTCUT => row.shortcut = Some(part.node),
                DISABLED_REASON => row.reason = Some(part.node),
                _ => {}
            }
        }
        collection
            .result_slots
            .retain(|node, _| row_index.contains_key(node));
        collection.rows = rows;
        let mut previous = None;
        if !collection.external && !collection.registered_palette() {
            if collection.exiting {
                collection.deferred_items = (collection.items != items).then_some(items);
            } else if collection.items != items {
                previous = Some(collection.replace_items(items));
            }
        }
        collection.index_rows();
        if !collection.exiting {
            collection.sync_row_visibility(tree);
        }
        if let Some(previous) = previous {
            collection.items_replaced(tree, &previous);
        }
        if was_authored_palette && collection.registered_palette() {
            collection.items.clear();
            collection.indices.clear();
            collection.deferred_items = None;
            collection.visible = None;
            collection.positions.clear();
            collection.focus.clear();
            collection.focus.clear_cursors();
            collection.active = None;
            collection.explicit_highlight = false;
            collection.result_offset = 0;
            collection.wheel_remainder = 0.0;
            if collection.open.presented
                && collection.content == collection.parts.content
                && !collection.sync_bound_query(tree)
            {
                collection.refresh_commands(tree);
            }
        }
    }

    pub(in crate::runtime) fn sync_collection(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.collection(id).is_some_and(|collection| {
            collection.open.presented
                && (!collection.has_palette_exit()
                    || !collection.embedded
                        && !collection.layer_live(tree)
                        && !collection
                            .content
                            .is_some_and(|content| self.floating.is_suspended(tree, content)))
        }) {
            self.retire_collection_presentation(tree, id);
        }
        let control = &mut self.controls[id];
        let focus_owner = match &control.behavior {
            Behavior::Collection(collection) => collection.editor_owner(control),
            _ => None,
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let content = collection.parts.content;
        collection.reconcile_select_press(tree);
        if collection.content != content {
            collection.clear_select_press(tree);
            collection.open_request = None;
            self.anchored_overlays.remove(&id);
            if collection.popup() {
                if let Some(previous) = collection.content {
                    self.floating.unregister(tree, previous);
                }
                collection.open.retire();
                collection.end_exit(tree, &mut self.owners);
                if !collection.embedded
                    && let Some(content) = content
                {
                    self.floating.park(tree, content);
                }
            }
            collection.content = content;
            collection.focus.clear();
            collection.focus.clear_cursors();
        }
        let suspended = !collection.embedded
            && content.is_some_and(|content| self.floating.is_suspended(tree, content));
        if suspended {
            collection.open.retire();
        } else if !collection.embedded
            && collection.open.requested_open
            && !collection.open.presented
            && content.is_some_and(|content| self.floating.opening(tree, content).is_some())
        {
            collection.open.set_presented(true);
            collection.reveal_after_layout = true;
        }
        let trigger = collection
            .parts
            .trigger
            .or(collection.parts.input)
            .unwrap_or(control.root);
        if collection.open_request.as_ref().is_some_and(|request| {
            request.open
                && (!collection.palette() && !request.is_live(tree, trigger)
                    || request.has_typeahead() && !request.typeahead_focus_is_current(tree))
        }) {
            collection.open_request = None;
        }
        if collection.exiting
            && !content.is_some_and(|node| tree.pseudo_state(node).contains(P::EXITING))
        {
            collection.end_exit(tree, &mut self.owners);
        }
        let open_changed = collection.observed_open != collection.authored_open;
        if open_changed {
            collection.observed_open = collection.authored_open;
            if collection.authored_open == Some(false) && collection.accepts_close_readback(tree) {
                collection.close(tree, &mut self.owners, &mut self.floating);
                self.anchored_overlays.remove(&id);
            }
        }
        if collection.embedded
            && let Some(content) = content
        {
            tree.set_control_hidden(content, !collection.open.presented);
        }
        if open_changed {
            collection.execution_frame = None;
        }
        let open_requested =
            collection.authored_open == Some(true) && !collection.open.presented && !suspended;
        if collection.exiting && !open_requested {
            return;
        }
        collection.sync_bound_query(tree);
        let mut focus = std::mem::take(&mut collection.focus);
        focus.retain(|request| {
            Some(request.owner()) == focus_owner && collection.reveal_index(tree, request).is_some()
        });
        collection.focus = focus;
        if collection
            .selection_stamp
            .as_ref()
            .is_none_or(|old| !same_selection(old, &control.value_state.accepted))
        {
            collection.sync_selection(&control.value_state.accepted);
        }
        if !collection.palette() && !collection.querying && !collection.has_active_ime(tree) {
            collection.inline_input_value = if collection.editable()
                && collection.parts.trigger.is_none()
                && !collection.multi_combobox()
            {
                collection.value_label(&control.value_state.accepted)
            } else {
                SmolStr::default()
            };
        }
        if !collection.popup()
            && let Some(owner) = focus_owner
        {
            let seat = collection.focus_seat.unwrap_or(SeatId::PRIMARY);
            if tree.focused_for_seat(seat) == Some(owner) {
                collection.focus_seat = Some(seat);
            } else if collection.focus_seat.is_some()
                && !tree
                    .focused_for_seat(seat)
                    .is_some_and(|focus| within(tree, focus, owner))
            {
                collection.leave_focus(tree, owner, seat);
            }
        }
        collection.sync_row_visibility(tree);
        if !collection.registered_palette()
            && (collection.focus_seat.is_some() || collection.open.presented)
            && collection.pending_focus_index(tree).is_none()
            && collection
                .active
                .is_none_or(|index| !collection.enabled_live(tree, index))
        {
            collection.active = collection
                .selected_index(tree, &control.value_state.accepted)
                .or_else(|| collection.initial_active(tree));
        }
        if collection.registered_palette() {
            collection.fit_command_window(collection.reveal_after_layout);
            collection.sync_command_slots(tree);
            collection.index_rows();
        }
        if collection.open.presented
            && !collection.embedded
            && let Some(content) = collection.content
        {
            let palette = collection.palette();
            let scrim = collection
                .scrim_color
                .unwrap_or(fret_render::Color::TRANSPARENT);
            let backdrop = collection.backdrop_blur;
            let inset = collection.placement_inset;
            let gap = collection.placement_gap;
            let controlled = collection.is_controlled_open();
            self.floating.update_layer(tree, content, |layer| {
                layer.focus_outside_requires_receipt = controlled;
                if palette {
                    layer.scrim_color = scrim;
                    layer.backdrop_blur = backdrop;
                    layer.placement_target = Some(PlacementTarget::ViewportTop(inset));
                } else if let Some(placement) = &mut layer.placement {
                    placement.gap = gap;
                }
            });
        }
        if open_requested {
            if collection.palette()
                && collection.open_request.as_ref().is_some_and(|request| {
                    request.open
                        && (!request.is_live(tree, trigger) || !request.focus_is_current(tree))
                })
            {
                // Keep the request associated with its readback across subsequent syncs.
                collection.open.set_requested_open(true);
                return;
            }
            let request = collection.open_request.as_ref().filter(|request| {
                request.open && (request.origin.payload.is_none() || request.focus_is_current(tree))
            });
            let queued_opener = request
                .is_none()
                .then(|| {
                    content.and_then(|panel| tree.peek_next_layer_command_context(panel).cloned())
                })
                .flatten();
            let (surface, seat) = request.map_or_else(
                || {
                    let default_seat = queued_opener
                        .as_ref()
                        .map_or(SeatId::PRIMARY, |opener| opener.seat());
                    (
                        tree.interaction_root(control.root),
                        self.floating.seat_for_request(
                            tree,
                            content.unwrap_or(control.root),
                            default_seat,
                        ),
                    )
                },
                |request| (request.origin.surface.node, request.seat),
            );
            let transaction = request.map(|request| request.origin.key);
            let context = request
                .and_then(|request| request.command_context.clone())
                .or(queued_opener);
            if self.present_collection(tree, surface, id, seat, context)
                && self
                    .collection(id)
                    .is_some_and(|collection| collection.open.presented)
            {
                let intent = self
                    .collection_mut(id)
                    .and_then(|collection| collection.open_request.take())
                    .filter(|request| request.applied && Some(request.origin.key) == transaction)
                    .and_then(|request| request.origin.payload);
                if let Some(intent) = intent {
                    self.apply_collection_open_intent(tree, surface, id, seat.seat(), intent);
                }
            }
        }
    }
}

pub(super) fn text_label(tree: &UiTree, node: NodeId) -> Option<SmolStr> {
    let text = tree.text_content(node)?.as_str();
    (!text.is_empty()).then(|| text.into())
}
