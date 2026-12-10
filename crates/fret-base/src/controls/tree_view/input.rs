use fret_core::{
    ChangeReason, CollectionTopology, EditPhase, NavDelegate, semantics::SemanticActionRequest,
};

use crate::{EditProposal, logical_axis::is_inline_forward, virtual_axis::VirtualRange};

use super::*;

impl TreeView {
    /// Returns the logical key of a reveal request waiting for its row to bind.
    pub fn pending_focus_key(&self, seat: SeatId) -> Option<&TextRowKey> {
        Some(&self.model.get(self.pending_focus_row_key(seat)?)?.row.key)
    }

    /// Returns the typed logical key awaiting realization for this seat.
    pub fn pending_focus_row_key(&self, seat: SeatId) -> Option<&RowKey> {
        Some(&self.focus_request(seat)?.key)
    }

    pub(super) fn focus_request(&self, seat: SeatId) -> Option<&VirtualFocusRequest<RowKey>> {
        self.focus_requests.get(seat)
    }

    fn cancel_focus_request(&mut self, seat: SeatId) {
        self.focus_requests.cancel(seat);
    }
}

impl BaseRuntime {
    /// Focuses the tree container and reveals a row addressed by [`TreeView::row_key`].
    /// The row becomes the active descendant after binding and layout if the seat still
    /// holds the focus revision captured for the reveal.
    pub fn focus_tree_item(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        RowKey::from_focus_key(key)
            .is_some_and(|key| self.focus_tree_item_by_key(tree, surface, id, &key, seat))
    }

    /// Focuses and reveals a row by its literal, typed key.
    pub fn focus_tree_item_by_key(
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
        let Some(control) = self.controls.get_mut(id) else {
            return false;
        };
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let topology = view.topology(tree);
        let (Some(index), Ok(axis), Some(rows)) = (
            topology
                .presentation_index(key)
                .filter(|_| topology.focusable(key)),
            view.axis(),
            &view.rows,
        ) else {
            return false;
        };
        if view.rename.is_some() {
            return false;
        }
        let first = view
            .focus_requests
            .first()
            .is_none_or(|pending| pending.seat == seat);
        let reveal = first
            .then(|| rows.reveal_offset(tree, &view.model, &axis, view.row_height, index))
            .flatten();
        if !view
            .focus_requests
            .request(tree, surface, control.root, seat, key.clone())
        {
            return false;
        }
        if let Some(offset) = reveal {
            rows.scroll_to(tree, offset, rows.viewport(tree, view.row_height));
        }
        tree.request_anim_frame(surface);
        true
    }

    /// Invalidates a request when the host changes focus ownership outside the tree.
    pub fn note_tree_focus_ownership_changed(&mut self, id: ControlId, seat: SeatId) {
        if let Some(view) = self.tree_view_mut(id) {
            view.focus_requests.note_focus_ownership_changed(seat);
        }
    }

    /// Records a host presentation change that bypasses routed window focus events.
    pub fn note_tree_surface_presentation_changed(&mut self, surface: NodeId) {
        for id in self.tree_views.iter().copied() {
            if let Behavior::TreeView(view) = &mut self.controls[id].behavior {
                view.focus_requests
                    .note_surface_presentation_changed(surface);
            }
        }
    }

    pub(in crate::runtime) fn restore_tree_item(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        request: fret_core::behaviors::LogicalFocusRestore,
    ) {
        let Some(view) = self.tree_view(id) else {
            return;
        };
        let model = &view.model;
        let Some(key) = RowKey::from_focus_key(&request.key) else {
            return;
        };
        let parent = request
            .previous_parent
            .as_deref()
            .and_then(RowKey::from_focus_key);
        let index = model.restore_index(&key, request.previous_index, parent.as_ref());
        if let Some(&index) = index.and_then(|index| model.visible.get(index)) {
            let key = model.entries[index].key.clone();
            self.focus_tree_item_by_key(tree, request.surface, id, &key, request.seat);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn activate_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        let view = self.tree_view(id)?;
        if view.rename.is_some() {
            return None;
        }
        let modifiers = tree.input_modifiers();
        let mut range_reveal_pending = false;
        let key = if target == control.root {
            if matches!(
                source,
                ChangeSource::Mouse | ChangeSource::Touch | ChangeSource::Pen | ChangeSource::Ray3D
            ) {
                return None;
            }
            if let Some(request) = view
                .focus_request(seat)
                .filter(|request| request.is_current(tree, control.root))
            {
                if !view.multiple || !modifiers.shift || source != ChangeSource::Keyboard {
                    return None;
                }
                range_reveal_pending = true;
                request.key.clone()
            } else {
                view.active_entry(tree, &control.accepted, seat)?
                    .key
                    .clone()
            }
        } else {
            view.row_typed_key(target)?.clone()
        };
        let info = view
            .row_info_by_key(&key)
            .filter(|_| view.topology(tree).eligibility(&key).is_selectable())?;
        let root = control.root;
        match self.part_owner(target).map(|owner| owner.part) {
            Some(TRIGGER) => self.expand_tree_from_input(
                tree,
                store,
                surface,
                id,
                (&key, !info.expanded),
                seat,
                source,
            ),
            Some(TOGGLE) => {
                let toggle = view.toggle_target(tree, surface, seat, &key)?;
                let checked = !tree.pseudo_state(toggle).contains(PseudoState::CHECKED);
                self.emit_tree_toggle(
                    tree,
                    id,
                    EditOrigin {
                        target: toggle,
                        surface,
                        seat,
                        source,
                    },
                    &key,
                    checked,
                )
            }
            Some(INPUT) => None,
            _ => {
                let activate = view.activate_on_click
                    || matches!(
                        source,
                        ChangeSource::Keyboard
                            | ChangeSource::Gamepad
                            | ChangeSource::Programmatic
                            | ChangeSource::Agent
                    );
                let control = self.controls.get_mut(id)?;
                let Behavior::TreeView(view) = &mut control.behavior else {
                    return None;
                };
                if !range_reveal_pending {
                    view.cancel_focus_request(seat);
                    view.land_cursor(tree.seat_stamp(seat), key.clone());
                }
                let proposal = view.select_value(
                    tree,
                    &control.value_state.accepted,
                    &key,
                    seat,
                    (modifiers, None),
                );
                let origin = EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source,
                };
                let selection = proposal.and_then(|(value, cursor)| {
                    self.submit_tree_selection(tree, store, id, origin, value, Some(cursor))
                });
                let activation = (activate && !range_reveal_pending)
                    .then(|| {
                        self.emit_control_action(
                            tree,
                            id,
                            crate::EditOrigin {
                                target: root,
                                surface,
                                seat,
                                source,
                            },
                            "activate",
                            Some(key.to_value()),
                        )
                    })
                    .flatten();
                selection.or(activation)
            }
        }
    }

    pub(super) fn submit_tree_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        value: UiValue,
        cursor: Option<SeatSelectionCursor<RowKey>>,
    ) -> Option<EditKey> {
        let control = self.state(id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || !tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                Interaction::Edit,
            )
        {
            return None;
        }
        let reason = ChangeReason::Programmatic;
        let key = self.begin_edit(tree, id, origin, reason)?;
        self.tree_view_mut(id)?.pending_cursor = cursor.map(|cursor| (key, cursor));
        self.preview_edit(
            tree,
            id,
            EditProposal::absolute(value, EditPhase::Commit, reason),
        )?;
        self.submit(tree, store, id)
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_tree_from_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        (key, expanded): (&RowKey, bool),
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        if !self
            .set_tree_row_expanded_by_key(tree, store, id, key, expanded)
            .ok()?
        {
            return None;
        }
        let root = self.controls[id].root;
        let payload = UiValue::Object(Arc::new(
            [
                ("key".into(), key.to_value()),
                ("expanded".into(), UiValue::Bool(expanded)),
            ]
            .into(),
        ));
        self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target: root,
                surface,
                seat,
                source,
            },
            "expand",
            Some(payload),
        )
        .or_else(|| self.tree_event_key(id, seat))
    }

    fn tree_event_key(&self, id: ControlId, seat: SeatId) -> Option<EditKey> {
        Some(EditKey {
            control: id,
            generation: self.state(id)?.generation,
            seat,
            tx: TransactionId::allocate().0,
        })
    }

    pub(in crate::runtime) fn semantic_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        let id = self.part_owner(request.target)?.control;
        let expanded = match request.action {
            SemanticsActions::EXPAND => true,
            SemanticsActions::COLLAPSE => false,
            _ => return None,
        };
        if !tree.can_interact_for_seat(surface, seat, request.target, Interaction::Activate) {
            return None;
        }
        let key = self.tree_view(id)?.row_typed_key(request.target)?.clone();
        self.expand_tree_from_input(
            tree,
            store,
            surface,
            id,
            (&key, expanded),
            seat,
            ChangeSource::Programmatic,
        )
    }

    pub(in crate::runtime) fn route_tree_view(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.seat;
        if matches!(input.event, InputEvent::WindowFocus(_)) {
            self.note_tree_surface_presentation_changed(input.surface);
        }
        if let Some((id, before)) = input.before.and_then(|node| self.target(input.tree, node))
            && let Some(view) = self.tree_view_mut(id)
            && view
                .focus_request(seat)
                .is_some_and(|request| !request.is_current(input.tree, before))
        {
            view.focus_requests.note_focus_ownership_changed(seat);
            view.cancel_focus_request(seat);
        }
        if matches!(
            input.event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerUp { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::WindowFocus(false)
                | InputEvent::Cancel { .. }
                | InputEvent::KeyDown {
                    stroke: fret_core::KeyStroke {
                        key: KeyCode::Escape,
                        ..
                    },
                    ..
                }
        ) {
            self.route_tree_hover(input);
        }
        if self.route_tree_swipe(input) {
            return true;
        }
        if input.event.scroll_delta().is_some() {
            if let Some((id, _)) = input.target.and_then(|node| self.target(input.tree, node))
                && self.tree_view(id).is_some()
            {
                let _ = self.refresh_tree_view(input.tree, input.store, id);
            }
            return false;
        }
        if let Some((id, before)) = input.before.and_then(|node| self.target(input.tree, node))
            && self
                .tree_view(id)
                .and_then(|view| view.rename.as_ref())
                .is_some_and(|rename| {
                    rename.editor == before
                        && rename.seat == seat
                        && rename.surface == input.surface
                })
        {
            let keyboard = match input.event {
                InputEvent::KeyDown {
                    stroke,
                    repeat: false,
                } if !stroke.modifiers.shortcut() => Some(&stroke.key),
                _ => None,
            };
            if !input.composing && matches!(keyboard, Some(KeyCode::Enter | KeyCode::NumpadEnter)) {
                self.commit_tree_rename(input.tree, input.store, id, true);
                return true;
            }
            if !input.composing
                && (keyboard == Some(&KeyCode::Escape)
                    || matches!(input.event, InputEvent::Cancel { .. }))
            {
                self.cancel_tree_rename(input.tree, id, true);
                self.project(input.tree, id);
                return true;
            }
            if matches!(input.event, InputEvent::WindowFocus(false)) {
                self.cancel_tree_rename(input.tree, id, false);
                self.project(input.tree, id);
            } else if !input.cleanup_only
                && input.tree.focused_for_seat(seat) != Some(before)
                && input.tree.marked_range_utf16(before).is_none()
            {
                self.commit_tree_rename(input.tree, input.store, id, false);
            }
            return false;
        }
        if input.cleanup_only {
            return false;
        }
        if let InputEvent::PointerDown {
            id: pointer,
            button: PointerButton::Primary,
            ..
        } = *input.event
        {
            if let Some((id, node)) = input.target.and_then(|node| self.target(input.tree, node))
                && let Some(view) = self.tree_view(id)
                && let Some(key) = view.row_typed_key(node).cloned()
                && view.topology(input.tree).eligibility(&key).is_selectable()
            {
                let root = self.controls[id].root;
                let _ = input.tree.set_focus_for_seat(input.surface, seat, root);
                let swiping = self
                    .begin_tree_swipe(input, id, node, pointer, &key)
                    .is_some();
                if let Some(view) = self.tree_view_mut(id) {
                    view.cancel_focus_request(seat);
                    view.land_cursor(input.tree.seat_stamp(seat), key);
                }
                if !swiping {
                    self.arm_tree_drag(
                        input.tree,
                        id,
                        node,
                        input.surface,
                        (input.pointer_device, pointer),
                    );
                }
                self.project(input.tree, id);
                return swiping;
            }
            return false;
        }
        let shoulder = match input.key() {
            Some(KeyCode::GamepadL1) => Some(NavDirection::Up),
            Some(KeyCode::GamepadR1) => Some(NavDirection::Down),
            _ => None,
        };
        if let Some(direction) = shoulder
            && let Some((id, _)) = input.before.and_then(|node| self.target(input.tree, node))
        {
            return self.reorder_tree_item(
                input.tree,
                input.surface,
                id,
                seat,
                direction,
                ChangeSource::Gamepad,
            );
        }
        let Some((id, node)) = Typeahead::input_owner(
            input.tree,
            input.surface,
            input.event,
            input.before,
            input.target,
        )
        .and_then(|node| self.target(input.tree, node)) else {
            return false;
        };
        if self.tree_view(id).is_none() {
            return false;
        }
        if let InputEvent::KeyDown { stroke, .. } = input.event {
            if stroke.primary_letter_for(input.tree.shortcut_platform(), b'a') {
                return self.select_all_tree(input, id);
            }
            if !stroke.modifiers.shortcut()
                && matches!(&stroke.key, KeyCode::Character(text) if text == "*")
            {
                return self.expand_tree_siblings(input, id);
            }
            if stroke.modifiers.alt
                && !stroke.modifiers.ctrl
                && !stroke.modifiers.meta
                && !stroke.modifiers.shift
                && let KeyCode::Arrow(direction @ (NavDirection::Up | NavDirection::Down)) =
                    stroke.key
            {
                let source = input.source();
                return self.reorder_tree_item(
                    input.tree,
                    input.surface,
                    id,
                    seat,
                    direction,
                    source,
                );
            }
        }
        if let Some(text) = Typeahead::input_text(input.event, input.composing) {
            return self.route_tree_typeahead(input, id, text);
        }
        let Some(key) = input.key() else {
            return false;
        };
        if key == KeyCode::Function(2) {
            return self.begin_tree_rename(input.tree, input.store, input.surface, id, seat);
        }
        if key == KeyCode::Delete {
            let control = &self.controls[id];
            let view = self.tree_view(id).expect("tree control");
            let topology = view.topology(input.tree);
            let mut selected = row_keys(&control.accepted).peekable();
            let had_selection = selected.peek().is_some();
            let mut seen = FxHashSet::default();
            let mut keys: Vec<_> = selected
                .filter(|key| topology.live_model_row(key) && seen.insert(key.clone()))
                .map(|key| key.to_value())
                .collect();
            if !had_selection
                && view.focus_request(seat).is_none()
                && let Some(entry) = view.active_entry(input.tree, &control.accepted, seat)
                && topology.focusable(&entry.key)
            {
                keys.push(entry.key.to_value());
            }
            return !keys.is_empty()
                && self
                    .emit_control_action(
                        input.tree,
                        id,
                        crate::EditOrigin {
                            target: control.root,
                            surface: input.surface,
                            seat,
                            source: ChangeSource::Keyboard,
                        },
                        "delete",
                        Some(UiValue::List(keys.into_iter().collect())),
                    )
                    .is_some();
        }
        let navigated = self.navigate_tree_view(input, id, node, &key);
        if navigated && let Some(view) = self.tree_view_mut(id) {
            view.active_cursor_seat = Some(input.tree.seat_stamp(seat));
        }
        navigated
    }

    fn select_all_tree(&mut self, input: &mut RoutedInput<'_>, id: ControlId) -> bool {
        if !self.controls[id].writable() {
            return false;
        }
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        if !view.multiple {
            return false;
        }
        let seat = input.seat;
        let mut selection = std::mem::take(&mut view.selection);
        let mut delta = std::mem::take(&mut view.selection_delta);
        let (value, cursor) = {
            let topology = view.topology(input.tree);
            let cursor = view
                .active_entry(input.tree, &control.value_state.accepted, seat)
                .filter(|entry| topology.focusable(&entry.key))
                .map(|entry| SeatSelectionCursor {
                    anchor: Some(entry.key.clone()),
                    range_head: Some(entry.key.clone()),
                });
            let value = crate::runtime::collection::propose_select_all(
                &mut selection,
                &mut delta,
                &topology,
                |selection| {
                    UiValue::List(
                        topology
                            .presentation_order()
                            .filter(|key| selection.contains(*key))
                            .map(RowKey::to_value)
                            .collect(),
                    )
                },
            );
            (value, cursor)
        };
        view.selection = selection;
        view.selection_delta = delta;
        view.selection_stamp = None;
        view.sync_selection(&control.value_state.accepted);
        let target = control.root;
        let source = input.source();
        self.submit_tree_selection(
            input.tree,
            input.store,
            id,
            EditOrigin {
                target,
                surface: input.surface,
                seat,
                source,
            },
            value,
            cursor,
        )
        .is_some()
    }

    fn expand_tree_siblings(&mut self, input: &mut RoutedInput<'_>, id: ControlId) -> bool {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let seat = input.seat;
        let Some(entry) = view.active_entry(input.tree, &control.value_state.accepted, seat) else {
            return false;
        };
        let siblings = entry
            .parent
            .map_or(&view.model.roots, |parent| {
                &view.model.entries[parent].children
            })
            .clone();
        let Ok(changed) = view.set_expanded(input.tree, &siblings, true) else {
            return true;
        };
        if changed.is_empty() {
            return true;
        }
        let root = control.root;
        let source = input.source();
        let _ = self.refresh_tree_view(input.tree, input.store, id);
        for key in changed {
            self.emit_control_action(
                input.tree,
                id,
                crate::EditOrigin {
                    target: root,
                    surface: input.surface,
                    seat,
                    source,
                },
                "expand",
                Some(UiValue::Object(Arc::new(
                    [
                        ("key".into(), key.to_value()),
                        ("expanded".into(), UiValue::Bool(true)),
                    ]
                    .into(),
                ))),
            );
        }
        true
    }

    fn route_tree_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        text: &str,
    ) -> bool {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return false;
        };
        let now = Typeahead::input_time(input.tree);
        if !input
            .tree
            .occupant_id(control.root)
            .is_some_and(|owner| view.typeahead.push_for(input.tree, owner, now, text))
        {
            return false;
        }
        let seat = input.seat;
        let current = view
            .navigation_entry(
                input.tree,
                control.root,
                &control.value_state.accepted,
                seat,
            )
            .map(|entry| &entry.key);
        let topology = view.topology(input.tree);
        let next = view
            .typeahead
            .find_key(input.tree, &topology, current, |key| {
                view.model.get(key).map(|entry| entry.row.label.as_str())
            })
            .cloned();
        if let Some(key) = next
            && self.focus_tree_item_by_key(input.tree, input.surface, id, &key, seat)
        {
            let _ = self.refresh_tree_view(input.tree, input.store, id);
        }
        true
    }

    fn navigate_tree_view(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        node: NodeId,
        key: &KeyCode,
    ) -> bool {
        let seat = input.seat;
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        let control = &self.controls[id];
        let entry = view.navigation_entry(input.tree, control.root, &control.accepted, seat);
        let Some(entry) = entry else {
            return false;
        };
        let Some(current) = entry.visible else {
            return false;
        };
        let shift = matches!(input.event, InputEvent::KeyDown { stroke, .. }
            if stroke.modifiers.shift);
        let extend = view.multiple
            && shift
            && matches!(
                key,
                KeyCode::Arrow(NavDirection::Up | NavDirection::Down)
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Home
                    | KeyCode::End
            )
            && matches!(input.event, InputEvent::KeyDown { stroke, .. }
                if !stroke.modifiers.shortcut());
        let range = extend.then(|| VirtualRange {
            fallback_anchor: view
                .focus_requests
                .range_anchor(input.tree, seat, || Some(entry.key.clone())),
            source: input.source(),
        });
        let topology = view.topology(input.tree);
        let focusable = |key: &&RowKey| topology.focusable(key);
        let next = match key {
            KeyCode::Home => topology.presentation_order().find(focusable),
            KeyCode::End => topology.presentation_order().rfind(focusable),
            KeyCode::PageUp | KeyCode::PageDown => {
                let (Some(rows), Ok(axis)) = (&view.rows, view.axis()) else {
                    return false;
                };
                let viewport = rows.viewport(input.tree, view.row_height);
                let (_, extent) = viewport.visible(&axis, viewport.offset);
                let down = *key == KeyCode::PageDown;
                let current_offset = axis.prefix(current.index);
                let destination = if down {
                    current_offset + extent
                } else {
                    current_offset - extent
                };
                let band = axis
                    .lookup(destination)
                    .min(axis.band_count().saturating_sub(1));
                if down {
                    topology
                        .keys_in(band..axis.band_count())
                        .find(focusable)
                        .or_else(|| topology.presentation_order().rfind(focusable))
                } else {
                    topology
                        .keys_in(0..band + 1)
                        .rfind(focusable)
                        .or_else(|| topology.presentation_order().find(focusable))
                }
            }
            KeyCode::Arrow(direction @ (NavDirection::Up | NavDirection::Down)) => {
                TreeNavigation::default().navigate(&topology, Some(&entry.key), *direction)
            }
            KeyCode::Arrow(direction @ (NavDirection::Left | NavDirection::Right)) => {
                let expand = is_inline_forward(*direction, rtl(input.tree, node));
                let expanded = current.end > current.index + 1;
                if expanded != expand
                    && !entry.children.is_empty()
                    && view.model.query.is_empty()
                    && topology.focusable(&entry.key)
                {
                    let key = entry.key.clone();
                    let source = input.tree.active_input_device_for_seat(seat).source();
                    self.expand_tree_from_input(
                        input.tree,
                        input.store,
                        input.surface,
                        id,
                        (&key, expand),
                        seat,
                        source,
                    );
                    return true;
                }
                if expand {
                    entry
                        .children
                        .iter()
                        .map(|&child| &view.model.entries[child].key)
                        .find(focusable)
                } else {
                    entry
                        .parent
                        .and_then(|parent| topology.focusable_ancestor(&view.model.entries[parent]))
                        .map(|parent| &parent.key)
                }
            }
            _ => return false,
        };
        if let Some(key) = next.cloned()
            && self.focus_tree_item_by_key(input.tree, input.surface, id, &key, seat)
        {
            let control = &mut self.controls[id];
            if let Behavior::TreeView(view) = &mut control.behavior {
                if let Some(range) = range {
                    view.focus_requests.set_range(seat, range);
                } else if !shift {
                    view.selection
                        .set_cursor(seat, SeatSelectionCursor::default());
                }
            }
            let _ = self.refresh_tree_view(input.tree, input.store, id);
        }
        true
    }
}
