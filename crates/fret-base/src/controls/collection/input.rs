use fret_core::{
    PointerId,
    input::{CueTrigger, Modifiers, PointerButton},
    text::TextContent,
};

use crate::{controls::pointer_lease::PointerLease, virtual_axis::VirtualRange};

use super::*;

#[derive(Debug)]
pub(super) struct SelectPress {
    lease: PointerLease,
    origin: [f32; 2],
    dragged: bool,
}

#[derive(Debug)]
pub(super) enum CollectionOpenIntent {
    Typeahead {
        buffer: Typeahead,
        matched: Option<RowKey>,
    },
    Navigate(KeyCode),
}

impl Collection {
    pub(super) fn keys(&self) -> ControlKeys {
        if self.editable() {
            return ControlKeys::VERTICAL
                | ControlKeys::PAGE
                | ControlKeys::ENTER
                | ControlKeys::EDITING
                | ControlKeys::PRESERVE_SHIFT;
        }
        self.navigation_keys()
    }

    pub(super) fn navigation_keys(&self) -> ControlKeys {
        let mut keys =
            ControlKeys::VERTICAL | ControlKeys::EDGES | ControlKeys::PAGE | Typeahead::KEYS;
        if self.range_selection() && (!self.popup() || self.open.presented) {
            keys |= ControlKeys::SELECT_ALL;
        }
        keys
    }

    fn open_navigation_index(
        &self,
        tree: &UiTree,
        accepted: &UiValue,
        key: &KeyCode,
        seat: SeatId,
    ) -> Option<usize> {
        match key {
            KeyCode::Arrow(NavDirection::Up) if self.selected_index(tree, accepted).is_none() => {
                self.navigate(tree, None, &KeyCode::End)
            }
            KeyCode::Arrow(_) => self.active,
            _ => self.move_active(tree, accepted, key, seat),
        }
    }
}

impl BaseRuntime {
    #[expect(
        clippy::too_many_arguments,
        reason = "Matches the runtime activation call"
    )]
    pub(in crate::runtime) fn activate_collection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
        semantic: bool,
    ) -> crate::SemanticDispatch {
        let mut consumed_activate = false;
        let edit_key = self.activate_collection_inner(
            tree,
            store,
            id,
            EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            semantic,
            &mut consumed_activate,
        );
        crate::SemanticDispatch {
            handled: consumed_activate || edit_key.is_some(),
            edit_key,
            consumed_activate,
        }
    }

    fn activate_collection_inner(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        semantic: bool,
        consumed_activate: &mut bool,
    ) -> Option<EditKey> {
        let EditOrigin {
            surface,
            seat,
            target,
            source,
        } = origin;
        let control = self.state(id)?;
        let collection = self.collection(id)?;
        if self
            .part_owner(target)
            .is_some_and(|part| part.part == CHIP_REMOVE)
        {
            let key = collection.chip_removals.get(&target)?.to_value();
            return self.remove_combobox_key(tree, store, id, origin, &key);
        }
        let click = |tree: &mut UiTree| {
            tree.with_input_origin(surface, seat, |tree| {
                tree.trigger_for_seat(target, &fret_core::input::EventKind::Click, source, seat)
            })
        };
        if collection.parts.close == Some(target) && collection.open.presented {
            if semantic || tree.input_activation() != Some(target) {
                *consumed_activate = click(tree);
            }
            self.close_collection(tree, id, source);
            return self.collection_event_key(id, seat);
        }
        let trigger = collection.parts.trigger == Some(target);
        let opener = trigger || collection.parts.input == Some(target);
        let dismiss = (trigger
            || opener && !collection.palette() && source == ChangeSource::Programmatic)
            && collection.open.presented
            && (collection.editable()
                || !matches!(source, ChangeSource::Keyboard | ChangeSource::Gamepad));
        if dismiss || opener && !collection.open.presented {
            if dismiss {
                if semantic && trigger {
                    *consumed_activate = click(tree);
                }
                self.close_collection(tree, id, source);
            } else {
                let opened = self.request_collection_open(tree, surface, id, seat, source);
                if trigger {
                    *consumed_activate = click(tree);
                }
                if !opened && !*consumed_activate {
                    return None;
                }
            }
            return self.collection_event_key(id, seat);
        }
        if collection.popup() && !collection.open.presented {
            return None;
        }
        let submit_editor = Some(target) == collection.editor_owner(control)
            && (!collection.editable()
                || matches!(source, ChangeSource::Keyboard | ChangeSource::Gamepad));
        if submit_editor
            && collection.kind == ControlKind::Autocomplete
            && !collection.explicit_highlight
        {
            return self.submit_autocomplete_text(tree, store, id, origin);
        }
        let index = match collection.row_nodes.get(&target).copied() {
            Some(index) if collection.bound_node(tree, index) == Some(target) => index,
            None if submit_editor
                && collection
                    .pending_focus_index_for_seat(tree, seat)
                    .is_none() =>
            {
                let index = collection.activation_index(tree, &control.accepted, seat)?;
                if collection.external && collection.bound_node(tree, index).is_none() {
                    return None;
                }
                index
            }
            _ => return None,
        };
        let choice = if (!semantic || source != ChangeSource::Programmatic)
            && tree.input_modifiers().shift
            && collection.range_selection()
        {
            OptionChoice::Extend {
                fallback_anchor: None,
            }
        } else {
            OptionChoice::Toggle
        };
        let palette = collection.palette();
        let direct_option = collection.bound_node(tree, index) == Some(target);
        if semantic && !palette && direct_option && collection.enabled_live(tree, index) {
            *consumed_activate = click(tree);
        }
        let edit =
            self.choose_collection_item(tree, store, (surface, seat, source), id, index, choice);
        if palette && direct_option && edit.is_some() {
            *consumed_activate = true;
        }
        edit
    }

    pub(super) fn collection_event_key(&self, id: ControlId, seat: SeatId) -> Option<EditKey> {
        Some(EditKey {
            control: id,
            generation: self.state(id)?.generation,
            seat,
            tx: TransactionId::allocate().0,
        })
    }

    fn begin_select_press(
        &mut self,
        input: &mut RoutedInput<'_>,
        pointer: PointerId,
        origin: [f32; 2],
    ) -> bool {
        let device = input.pointer_device;
        if input.cleanup_only
            || !input.physical_pointer
            || input.composing
            || !origin.into_iter().all(f32::is_finite)
            || !input
                .tree
                .pointer_hover_eligible_for_device(device, pointer)
        {
            return false;
        }
        let Some((id, trigger)) = input
            .target
            .and_then(|target| self.target(input.tree, target))
        else {
            return false;
        };
        let Some(content) = self
            .collection(id)
            .filter(|collection| {
                collection.kind == ControlKind::Select
                    && collection.parts.trigger == Some(trigger)
                    && !collection.open.presented
            })
            .and_then(|collection| collection.content)
        else {
            return false;
        };
        let route = input.pointer_route();
        let seat = input.seat;
        let source = input.source();
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, trigger, Interaction::Activate)
        {
            return false;
        }
        let Some(mut lease) = PointerLease::new_pointer_with_button(
            input.tree,
            route,
            trigger,
            PointerButton::Primary,
        ) else {
            return false;
        };
        if !lease.claim_popup_press(input.tree) {
            return false;
        }
        self.resume_collection_hover(id);
        let result = self.activate_collection(
            input.tree,
            input.store,
            input.surface,
            id,
            trigger,
            seat,
            source,
            false,
        );
        if result.handled && lease.transfer_popup_press(input.tree, content, false) {
            let collection = self.collection_mut(id).expect("select exists");
            collection.clear_select_press(input.tree);
            collection.select_press = Some(SelectPress {
                lease,
                origin,
                dragged: false,
            });
        } else {
            lease.release(input.tree);
        }
        true
    }

    fn route_select_press(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let route = input.pointer_route();
        if input.event.pointer_id().is_none() {
            let cancelled: SmallVec<[_; 2]> = self
                .anchored_overlays
                .iter()
                .copied()
                .filter(|&id| {
                    self.collection(id)
                        .and_then(|collection| collection.select_press.as_ref())
                        .is_some_and(|press| press.lease.matches_cancel(route))
                })
                .collect();
            for id in cancelled {
                if let Some(collection) = self.collection_mut(id) {
                    collection.clear_select_press(input.tree);
                }
            }
            return false;
        }
        if let InputEvent::PointerDown {
            id,
            point,
            button: PointerButton::Primary,
        } = *input.event
        {
            return self.begin_select_press(input, id, point);
        }
        let Some(capture) = input.capture_before else {
            return false;
        };
        let Some(owner) = self.part_owner(capture.target) else {
            return false;
        };
        let id = owner.control;
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let Some(press) = &mut collection.select_press else {
            return false;
        };
        let lease = press.lease;
        if collection.content != Some(capture.target)
            || lease.owner.node != capture.target
            || !lease.matches_input(route)
        {
            return false;
        }
        if lease.matches_cancel(route) || !lease.is_pointer_live(input.tree) {
            collection.clear_select_press(input.tree);
            return true;
        }
        let (point, release) = match *input.event {
            InputEvent::PointerMove { point, .. }
                if !input.cleanup_only
                    && input.physical_pointer
                    && input.target == Some(capture.target) =>
            {
                if !lease.has_capture(input.tree) {
                    collection.clear_select_press(input.tree);
                    return false;
                }
                press.dragged |=
                    (point[0] - press.origin[0]).hypot(point[1] - press.origin[1]) >= 5.0;
                (point, false)
            }
            InputEvent::PointerUp {
                point,
                button: PointerButton::Primary,
                ..
            } => {
                let press = collection.select_press.take().expect("active select press");
                let moved = press.dragged
                    || (point[0] - press.origin[0]).hypot(point[1] - press.origin[1]) >= 5.0;
                if !lease.accepts_release(route, Some(capture), capture.target) || !moved {
                    return true;
                }
                (point, true)
            }
            _ => return false,
        };
        let seat = input.seat;
        let Some((option, index)) = self.select_drag_option(input, id, point) else {
            return true;
        };
        if release {
            let source = input.source();
            let _ = input
                .tree
                .emit_cue(option, CueTrigger::Click, source, seat, point);
            self.activate_collection(
                input.tree,
                input.store,
                input.surface,
                id,
                option,
                seat,
                source,
                true,
            );
        } else {
            self.highlight(input.tree, input.surface, id, index, seat, false);
        }
        true
    }

    fn select_drag_option(
        &self,
        input: &RoutedInput<'_>,
        id: ControlId,
        point: [f32; 2],
    ) -> Option<(NodeId, usize)> {
        let hit = input
            .tree
            .hit_test_with(input.surface, point, input.hit_filter)?;
        let (owner, option) = self.target(input.tree, hit)?;
        let collection = self.collection(id)?;
        let index = *collection.row_nodes.get(&option)?;
        (owner == id
            && collection.position(index).is_some()
            && collection.bound_node(input.tree, index) == Some(option)
            && collection.enabled_live(input.tree, index)
            && input.tree.can_interact_for_seat(
                input.surface,
                input.seat,
                option,
                Interaction::Activate,
            )
            && input.hit_filter.is_none_or(|filter| {
                input
                    .tree
                    .layout_point(option, point)
                    .zip(input.tree.bounds(option))
                    .is_some_and(|(point, bounds)| {
                        filter(option, [point[0] - bounds.x, point[1] - bounds.y])
                    })
            }))
        .then_some((option, index))
    }

    pub(in crate::runtime) fn collection_enter_precedes_form(
        &self,
        input: &RoutedInput<'_>,
    ) -> bool {
        !input.composing
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
            if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut())
            && input
                .before
                .and_then(|node| self.target(input.tree, node))
                .is_some_and(|(id, target)| {
                    self.collection(id).is_some_and(|collection| {
                        collection.editor_owner(&self.controls[id]) == Some(target)
                            && (collection.open.presented
                                && (collection
                                    .pending_focus_index_for_seat(input.tree, input.seat)
                                    .is_some()
                                    || collection
                                        .activation_index(
                                            input.tree,
                                            self.controls[id].accepted_value(),
                                            input.seat,
                                        )
                                        .is_some()
                                        && (collection.kind == ControlKind::Autocomplete
                                            && collection.explicit_highlight
                                            || collection.kind == ControlKind::Combobox))
                                || collection.multi_combobox()
                                    && !collection.loading
                                    && !collection.filter_query.is_empty()
                                    && self.control_action_route(id, target, CREATE).is_some())
                    })
                })
    }

    pub(in crate::runtime) fn route_collection(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.seat;
        if matches!(input.event, InputEvent::WindowFocus(false)) {
            let blurred: SmallVec<[ControlId; 2]> = input
                .tree
                .focused_seats()
                .filter_map(|(_, node)| self.target(input.tree, node).map(|(id, _)| id))
                .collect();
            for id in blurred {
                if let Some(collection) = self.collection_mut(id) {
                    collection.open_request.take_if(|request| {
                        request.origin.is_on_surface(input.surface) && request.has_typeahead()
                    });
                }
            }
        }
        for focus in [input.before, input.tree.focused_for_seat(seat)]
            .into_iter()
            .flatten()
        {
            let Some((id, _)) = self.target(input.tree, focus) else {
                continue;
            };
            let Some(collection) = self.collection(id) else {
                continue;
            };
            let control = &self.controls[id];
            let focused = input.tree.focused_for_seat(seat);
            if !collection.popup() {
                let entered = focused.is_some_and(|node| within(input.tree, node, control.root));
                if entered && collection.focus_seat.is_none() {
                    let collection = self.collection_mut(id).expect("collection exists");
                    collection.focus_seat = Some(seat);
                    self.project(input.tree, id);
                } else if !entered && input.before == Some(focus) {
                    let owner = control.root;
                    let collection = self.collection_mut(id).expect("collection exists");
                    collection.leave_focus(input.tree, owner, seat);
                    self.project(input.tree, id);
                }
            } else if !input.cleanup_only
                && collection.open.presented
                && collection.opening_seat == seat
                && !collection.palette()
                && focused
                    .is_none_or(|node| !collection.contains_focus(input.tree, control.root, node))
            {
                self.close_collection(input.tree, id, input.source());
            }
        }
        let source = input.source();
        if !input.cleanup_only {
            self.settle_collection_popups(input.tree, input.surface, seat, source);
        }
        if self.route_select_press(input) {
            return true;
        }
        if let Some((id, _)) = input
            .before
            .and_then(|target| self.target(input.tree, target))
            && let Some(collection) = self.collection_mut(id)
            && collection.focus.get(seat).is_some()
            && collection
                .pending_focus_index_for_seat(input.tree, seat)
                .is_none()
        {
            collection.focus.cancel(seat);
        }
        if input.cleanup_only {
            return false;
        }
        if let Some(scroll) = input.event.scroll_delta()
            && !matches!(input.event, InputEvent::Wheel { modifiers, .. }
                | InputEvent::TrackpadScroll { modifiers, .. } if modifiers.ctrl)
            && let Some((id, _)) = input
                .target
                .and_then(|target| self.target(input.tree, target))
            && let Some(collection) = self
                .collection_mut(id)
                .filter(|collection| collection.registered_palette() && collection.open.presented)
            && let Some(content) = collection.content
            && input.target.is_some_and(|target| {
                within(
                    input.tree,
                    target,
                    collection.parts.results.unwrap_or(content),
                )
            })
        {
            return self.scroll_command_results(input.tree, id, scroll[1]);
        }
        let pointer = matches!(
            input.event,
            InputEvent::PointerDown { .. } | InputEvent::PointerMove { .. }
        );
        let target = if pointer { input.target } else { input.before };
        let Some((id, target)) = target.and_then(|target| self.target(input.tree, target)) else {
            return false;
        };
        if self.collection(id).is_none() || input.tree.kind(target).is_none() {
            return false;
        }
        if let InputEvent::PointerMove {
            id: pointer,
            point,
            delta,
        } = *input.event
        {
            if !input.physical_pointer
                || input.composing
                || matches!(pointer, fret_core::PointerId::Touch(_))
            {
                return false;
            }
            let resumed_hover = if let Some(motion) = self
                .collection_mut(id)
                .and_then(|collection| collection.keyboard_hover.as_mut())
            {
                if delta.iter().all(|component| component.is_finite()) {
                    motion[0] += delta[0];
                    motion[1] += delta[1];
                }
                if motion[0].hypot(motion[1]) <= 1.0 {
                    return false;
                }
                if input.tree.pointer_hover_eligible(pointer) {
                    self.resume_collection_hover(id);
                }
                true
            } else {
                false
            };
            let Some(collection) = self.collection(id) else {
                return false;
            };
            if (input
                .tree
                .pointer_hovers_for_device(input.pointer_device, pointer, target)
                || resumed_hover
                    && input
                        .tree
                        .hit_test_with(input.surface, point, input.hit_filter)
                        .and_then(|hit| self.target(input.tree, hit))
                        == Some((id, target)))
                && (!collection.popup() || collection.open.presented)
                && let Some(index) =
                    successors(Some(target), |&node| input.tree.parent(node))
                        .take_while(|node| *node != self.controls[id].root)
                        .find_map(|node| {
                            collection.row_nodes.get(&node).copied().filter(|&index| {
                                collection.bound_node(input.tree, index) == Some(node)
                            })
                        })
                && collection.active != Some(index)
                && collection.position(index).is_some()
                && collection.enabled_live(input.tree, index)
            {
                self.highlight(input.tree, input.surface, id, index, seat, false);
            }
            return false;
        }
        if matches!(input.event, InputEvent::PointerDown { .. }) {
            self.resume_collection_hover(id);
        }
        let Some(collection) = self.collection(id) else {
            return false;
        };
        let editor = Some(target) == collection.editor_owner(&self.controls[id]);
        let trigger = collection.parts.trigger == Some(target);
        if !editor && !trigger {
            return false;
        }
        let editable = editor && collection.editable();
        let palette = collection.palette();
        if palette
            && collection.embedded
            && collection.open.presented
            && matches!(input.key(), Some(KeyCode::Escape))
            && !input.composing
            && !collection.composing(input.tree)
        {
            self.close_collection(input.tree, id, input.source());
            return true;
        }
        if editable && input.tree.semantic_flags(target).contains(F::SECRET) {
            return false;
        }
        if input.composing || input.tree.marked_range_utf16(target).is_some() {
            if editable
                && matches!(input.event, InputEvent::TextCommit(_))
                && input.tree.marked_range_utf16(target).is_none()
            {
                return self.update_collection_query(input, id, target);
            }
            if editable {
                if matches!(input.key(), Some(KeyCode::Escape))
                    && input.tree.marked_range_utf16(target).is_none()
                {
                    self.sync_collection_editor_text(input.tree, id, target);
                } else {
                    self.read_collection_editor(input.tree, id, target, QueryUpdate::Preedit);
                }
            }
            return false;
        }
        if input.target != Some(target) && input.tree.input_control_key() != Some(target) {
            return false;
        }
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, target, Interaction::Focus)
        {
            return false;
        }
        if editable
            && collection.multi_combobox()
            && collection.inline_input_value.is_empty()
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if stroke.key == KeyCode::Backspace && stroke.modifiers.without_locks() == Modifiers::default())
            && matches!(input.tree.text_content(target), Some(TextContent::Plain(text)) if text.is_empty())
            && let Some(key) = self.controls[id]
                .accepted_value()
                .as_list()
                .and_then(|keys| keys.last())
                .cloned()
        {
            return self
                .remove_combobox_key(
                    input.tree,
                    input.store,
                    id,
                    EditOrigin {
                        target,
                        surface: input.surface,
                        seat,
                        source,
                    },
                    &key,
                )
                .is_some();
        }
        if editable
            && matches!(
                input.event,
                InputEvent::TextCommit(_) | InputEvent::KeyDown { .. }
            )
        {
            self.update_collection_query(input, id, target);
        }
        if matches!(
            input.event,
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                ..
            }
        ) && editable
            && !palette
        {
            if !self
                .collection(id)
                .is_some_and(|collection| collection.open.presented)
            {
                self.request_collection_open(input.tree, input.surface, id, seat, input.source());
            }
            return false;
        }
        if !editable
            && Typeahead::input_owner(
                input.tree,
                input.surface,
                input.event,
                input.before,
                input.target,
            ) == Some(target)
            && let Some(text) = Typeahead::input_text(input.event, input.composing)
        {
            return self.route_collection_typeahead(input, id, target, text);
        }
        let (key, modifiers, repeat) = match input.event {
            InputEvent::KeyDown { stroke, repeat } => (&stroke.key, stroke.modifiers, *repeat),
            InputEvent::Navigate {
                direction: NavDirection::Up,
                ..
            } => (
                &KeyCode::Arrow(NavDirection::Up),
                Modifiers::default(),
                false,
            ),
            InputEvent::Navigate {
                direction: NavDirection::Down,
                ..
            } => (
                &KeyCode::Arrow(NavDirection::Down),
                Modifiers::default(),
                false,
            ),
            _ => return false,
        };
        let source = input.source();
        let open = self
            .collection(id)
            .is_some_and(|collection| collection.open.presented);
        if editable
            && !modifiers.shortcut()
            && !(palette && modifiers.shift)
            && !repeat
            && matches!(key, KeyCode::Enter | KeyCode::NumpadEnter)
        {
            let Some(collection) = self.collection(id) else {
                return false;
            };
            if collection
                .pending_focus_index_for_seat(input.tree, seat)
                .is_some()
            {
                return true;
            }
            let index =
                collection.activation_index(input.tree, self.controls[id].accepted_value(), seat);
            if collection.multi_combobox()
                && !collection.loading
                && !collection.filter_query.is_empty()
                && index.is_none()
                && self.control_action_route(id, target, CREATE).is_some()
                && input
                    .tree
                    .can_interact_for_seat(input.surface, seat, target, Interaction::Edit)
            {
                return self
                    .emit_control_action(
                        input.tree,
                        id,
                        EditOrigin {
                            target,
                            surface: input.surface,
                            seat,
                            source,
                        },
                        CREATE,
                        Some(UiValue::from(collection.filter_query.as_str())),
                    )
                    .is_some();
            }
            if !open && collection.kind == ControlKind::Combobox {
                return self.request_collection_open(input.tree, input.surface, id, seat, source);
            }
            if collection.kind == ControlKind::Autocomplete && !collection.explicit_highlight {
                return self
                    .submit_autocomplete_text(
                        input.tree,
                        input.store,
                        id,
                        EditOrigin {
                            target,
                            surface: input.surface,
                            seat,
                            source,
                        },
                    )
                    .is_some();
            }
            if let Some(index) = index {
                return self
                    .choose_collection_item(
                        input.tree,
                        input.store,
                        (input.surface, seat, source),
                        id,
                        index,
                        OptionChoice::Toggle,
                    )
                    .is_some()
                    || palette;
            }
            if palette {
                let _ = input.tree.trigger_for_seat(
                    target,
                    &fret_core::input::EventKind::Submit,
                    source,
                    seat,
                );
            }
            return palette;
        }
        if input.tree.input_control_key() != Some(target) || (editable && modifiers.shift) {
            return false;
        }
        let popup = self.collection(id).is_some_and(Collection::popup);
        match key {
            KeyCode::Arrow(NavDirection::Down | NavDirection::Up)
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown => {
                let was_closed = popup && !open;
                if was_closed
                    && self.collection(id).is_some_and(|collection| {
                        collection.authored_open == Some(false)
                            && (collection.kind == ControlKind::Select
                                || collection.kind == ControlKind::Combobox
                                    && matches!(key, KeyCode::Arrow(_)))
                    })
                {
                    return self.request_collection_open_with_intent(
                        input.tree,
                        input.surface,
                        id,
                        seat,
                        source,
                        Some(CollectionOpenIntent::Navigate(key.clone())),
                    );
                }
                if was_closed
                    && !self.request_collection_open(
                        input.tree,
                        input.surface,
                        id,
                        seat,
                        input.source(),
                    )
                {
                    return false;
                }
                let Some(collection) = self.collection(id) else {
                    return false;
                };
                if popup && !collection.open.presented {
                    return true;
                }
                let accepted = self.controls[id].accepted_value();
                let next = if was_closed {
                    collection.open_navigation_index(input.tree, accepted, key, seat)
                } else {
                    collection
                        .move_active(input.tree, accepted, key, seat)
                        .or_else(|| {
                            (collection.kind == ControlKind::Autocomplete
                                && matches!(key, KeyCode::Arrow(_)))
                            .then_some(collection.active)
                            .flatten()
                            .filter(|&index| collection.enabled_live(input.tree, index))
                        })
                };
                if let Some(index) = next {
                    let range =
                        (modifiers.shift && collection.range_selection()).then(|| VirtualRange {
                            fallback_anchor: collection.focus.range_anchor(
                                input.tree,
                                seat,
                                || {
                                    collection
                                        .current_index(input.tree, accepted, seat)
                                        .and_then(|index| collection.items.get(index))
                                        .map(|item| item.key.clone())
                                },
                            ),
                            source,
                        });
                    self.suspend_collection_hover(id);
                    self.highlight(input.tree, input.surface, id, index, seat, true);
                    if let Some(range) = range {
                        if self.collection_mut(id).is_some_and(|collection| {
                            collection.focus.set_range(seat, range.clone())
                        }) {
                            return true;
                        }
                        self.choose_collection_item(
                            input.tree,
                            input.store,
                            (input.surface, seat, source),
                            id,
                            index,
                            OptionChoice::Extend {
                                fallback_anchor: range.fallback_anchor,
                            },
                        );
                    }
                } else if !popup && let InputEvent::Navigate { direction, .. } = input.event {
                    return input.tree.continue_nav_at_boundary(
                        input.surface,
                        seat,
                        self.controls[id].root,
                        *direction,
                    );
                }
            }
            KeyCode::Character(_)
                if (!popup || open)
                    && matches!(
                        input.event,
                        InputEvent::KeyDown { stroke, .. }
                            if stroke.primary_letter_for(input.tree.shortcut_platform(), b'a')
                    )
                    && self.collection(id).is_some_and(Collection::range_selection) =>
            {
                let writable = self.collection(id).is_some_and(|collection| {
                    collection.selection_writable(input.tree, &self.controls[id])
                });
                if !writable {
                    return false;
                }
                let control = &mut self.controls[id];
                let Behavior::Collection(collection) = &mut control.behavior else {
                    return false;
                };
                let mut selection = std::mem::take(&mut collection.selection);
                let mut delta = std::mem::take(&mut collection.selection_delta);
                let value = {
                    let topology = OptionsTopology::new(collection, input.tree);
                    propose_select_all(&mut selection, &mut delta, &topology, |selection| {
                        ordered_selection(selection, |key| collection.indices.get(key).copied())
                    })
                };
                collection.selection = selection;
                collection.selection_delta = delta;
                collection.sync_selection(&control.value_state.accepted);
                return self
                    .submit_collection_value(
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
                        None,
                    )
                    .is_some();
            }
            _ => return false,
        }
        true
    }

    fn route_collection_typeahead(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        owner: NodeId,
        text: &str,
    ) -> bool {
        let seat = input.seat;
        let now = Typeahead::input_time(input.tree);
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        let Some(owner) = input.tree.occupant_id(owner) else {
            return false;
        };
        let closed = collection.popup() && !collection.open.presented;
        if closed
            && collection.kind == ControlKind::Select
            && collection.authored_open == Some(false)
        {
            let selected = collection.selected_index(input.tree, &control.value_state.accepted);
            if let Some(request) = collection.open_request.as_ref()
                && request.open
                && request.origin.seat() == seat
                && request.origin.is_on_surface(input.surface)
                && request.is_live(input.tree, owner.node)
                && request.typeahead_focus_is_current(input.tree)
                && request.has_typeahead()
            {
                let mut request = collection.open_request.take().unwrap();
                let Some(CollectionOpenIntent::Typeahead { buffer, matched }) =
                    &mut request.origin.payload
                else {
                    unreachable!();
                };
                if !buffer.is_active(now) {
                    *matched = None;
                }
                let handled = buffer.push_for(input.tree, owner, now, text);
                if handled {
                    let current = matched.as_ref().and_then(|key| collection.indices.get(key));
                    if let Some(index) = collection.match_typeahead(
                        input.tree,
                        current.copied().or(selected),
                        buffer,
                    ) {
                        *matched = Some(collection.items[index].key.clone());
                    }
                }
                collection.open_request = Some(request);
                return handled;
            }
            let mut buffer = Typeahead::default();
            if !buffer.push_for(input.tree, owner, now, text) {
                return false;
            }
            let matched = collection
                .match_typeahead(input.tree, selected, &buffer)
                .map(|index| collection.items[index].key.clone());
            return self.request_collection_open_with_intent(
                input.tree,
                input.surface,
                id,
                seat,
                input.source(),
                Some(CollectionOpenIntent::Typeahead { buffer, matched }),
            );
        }
        if !collection.typeahead.push_for(input.tree, owner, now, text) {
            return false;
        }
        let current = if closed {
            collection.selected_index(input.tree, &control.value_state.accepted)
        } else {
            collection.current_index(input.tree, &control.value_state.accepted, seat)
        };
        if closed
            && !self.request_collection_open(input.tree, input.surface, id, seat, input.source())
        {
            return false;
        }
        if let Some(index) = self
            .collection(id)
            .filter(|collection| !collection.popup() || collection.open.presented)
            .and_then(|collection| collection.typeahead_match(input.tree, current))
        {
            self.suspend_collection_hover(id);
            self.highlight(input.tree, input.surface, id, index, seat, true);
        }
        true
    }

    pub(super) fn apply_collection_open_intent(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        intent: CollectionOpenIntent,
    ) {
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        let accepted = &control.value_state.accepted;
        let index = match intent {
            CollectionOpenIntent::Typeahead { buffer, matched } => {
                collection.typeahead = buffer;
                matched
                    .as_ref()
                    .and_then(|key| collection.indices.get(key).copied())
                    .filter(|&index| collection.enabled_live(tree, index))
                    .or_else(|| {
                        collection.typeahead_match(tree, collection.selected_index(tree, accepted))
                    })
            }
            CollectionOpenIntent::Navigate(key) => {
                collection.open_navigation_index(tree, accepted, &key, seat)
            }
        };
        if let Some(index) = index {
            self.suspend_collection_hover(id);
            self.highlight(tree, surface, id, index, seat, true);
        }
    }

    fn suspend_collection_hover(&mut self, id: ControlId) {
        if let Some(collection) = self.collection_mut(id) {
            collection.keyboard_hover = Some([0.0; 2]);
        }
    }

    fn resume_collection_hover(&mut self, id: ControlId) {
        if let Some(collection) = self.collection_mut(id) {
            collection.keyboard_hover = None;
        }
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn reconcile_select_presses(&mut self, tree: &mut UiTree) {
        for &id in &self.anchored_overlays {
            if let Behavior::Collection(collection) = &mut self.controls[id].behavior {
                collection.reconcile_select_press(tree);
            }
        }
    }
}

impl Collection {
    pub(super) fn reconcile_select_press(&mut self, tree: &mut UiTree) {
        if self.select_press.as_ref().is_some_and(|press| {
            !press.lease.is_pointer_live(tree) || !press.lease.has_capture(tree)
        }) {
            self.clear_select_press(tree);
        }
    }

    pub(super) fn clear_select_press(&mut self, tree: &mut UiTree) {
        if let Some(press) = self.select_press.take() {
            press.lease.release(tree);
        }
    }
}
