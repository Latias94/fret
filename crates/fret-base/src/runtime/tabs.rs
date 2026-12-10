use std::{iter::successors, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, CollectionTopology, EditMode, EditPhase, InputEvent,
    ItemEligibility, KeyCode, NavDirection, NodeId, PointerButton, PseudoState, SeatId, UiTree,
    WakeReason,
    behaviors::{Interaction, KeepLifecycle, selection::LinearNavDelegate},
    input::TransactionId,
    semantics::Orientation,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, PathId, PathOrigin, UiValue, WriterAuthority,
    expr::VectorChannel,
    frame::SettlementOutcome,
    patch::{
        ControllerCandidate, ControllerProjections, MountDelta, MountedBlueprint, SubtreeBindings,
    },
};
use smallvec::SmallVec;

use super::{BaseRuntime, RoutedInput, within};
use crate::{
    ControlId, ControlState, DraftPhase, EditKey, EditOrigin, EditProposal, ReadPort, RowKey,
    ValuePort,
    controls::{
        Behavior,
        pointer_lease::PointerLease,
        tabs::{
            FallbackRequest, QueuedActivation, TabActivation, TabTopology, Tabs, nearby_tabs,
            sync_panel_focus,
        },
    },
    logical_axis::{is_inline_forward, is_rtl},
    port::WriteRoute,
    registry::{CLOSE, INDICATOR, PANEL, STRIP, TAB, TRIGGER},
};

struct HeaderTopology<'nodes, I> {
    tree: &'nodes UiTree,
    surface: NodeId,
    seat: SeatId,
    order: I,
}

#[derive(Debug)]
pub(super) struct MiddleTabPress {
    pub(super) control: ControlId,
    pub(super) header: NodeId,
    pub(super) key: RowKey,
    lease: PointerLease,
}

impl<'nodes, I> CollectionTopology<NodeId> for HeaderTopology<'nodes, I>
where
    I: DoubleEndedIterator<Item = &'nodes NodeId> + Clone,
{
    fn eligibility(&self, key: &NodeId) -> ItemEligibility {
        if self
            .tree
            .can_interact_for_seat(self.surface, self.seat, *key, Interaction::Focus)
        {
            ItemEligibility::EXISTS | ItemEligibility::VISIBLE | ItemEligibility::FOCUSABLE
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a NodeId>
    where
        NodeId: 'a,
    {
        self.order.clone().map(|node| -> &'a NodeId { node })
    }
}

pub(super) fn navigate_headers<'nodes>(
    tree: &'nodes UiTree,
    surface: NodeId,
    seat: SeatId,
    order: impl DoubleEndedIterator<Item = &'nodes NodeId> + Clone,
    current: NodeId,
    key: &KeyCode,
    orientation: Orientation,
) -> Option<NodeId> {
    let key = match key {
        KeyCode::Arrow(direction @ (NavDirection::Left | NavDirection::Right)) => {
            if is_inline_forward(*direction, is_rtl(tree, current)) {
                &KeyCode::Arrow(NavDirection::Right)
            } else {
                &KeyCode::Arrow(NavDirection::Left)
            }
        }
        KeyCode::Arrow(_) | KeyCode::Home | KeyCode::End => key,
        _ => return None,
    };
    let topology = HeaderTopology {
        tree,
        surface,
        seat,
        order,
    };
    LinearNavDelegate::new(orientation, true, 1)
        .navigate_key(&topology, Some(&current), key)
        .copied()
}

impl Tabs {
    pub(super) fn navigate(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        target: NodeId,
        key: &KeyCode,
    ) -> Option<NodeId> {
        if tree.focused_for_seat(seat) != Some(target) {
            return None;
        }
        navigate_headers(
            tree,
            surface,
            seat,
            self.tabs.iter().map(|tab| &tab.header),
            target,
            key,
            self.orientation,
        )
    }
}

impl BaseRuntime {
    pub(super) fn route_tabs_input(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let down = match *input.event {
            InputEvent::PointerDown {
                button: PointerButton::Middle,
                ..
            } => true,
            InputEvent::PointerUp {
                button: PointerButton::Middle,
                ..
            } => false,
            InputEvent::PointerLeave { .. } => {
                self.cleanup_tab_presses(input);
                return false;
            }
            _ => return self.route_tabs_close(input),
        };
        let Some((device, pointer)) = input.pointer_contact() else {
            return false;
        };
        let surface = input.surface;
        let contact = (surface, (device, pointer));
        let previous = self.tab_close_presses.remove(&contact);
        let source = input.source();
        let seat = input.seat;
        if !down
            && input
                .tree
                .take_middle_click_for_device(surface, device, pointer)
                .is_none()
        {
            return false;
        }
        let route = input.pointer_route();
        let tree = &*input.tree;
        if input
            .capture_before
            .is_some_and(|capture| capture.button == PointerButton::Primary)
            && tree
                .pointer_press_count_for_device(device, pointer)
                .is_none()
        {
            return false;
        }
        let Some((id, target)) =
            successors(input.target, |&node| tree.parent(node)).find_map(|node| {
                let owner = self.part_owner(node)?;
                matches!(owner.part, TAB | CLOSE).then_some((owner.control, node))
            })
        else {
            return false;
        };
        let Some(tab) = self.closable_tab(tree, surface, id, target, seat) else {
            return false;
        };
        if down {
            let Some(lease) = PointerLease::new_pointer_with_button(
                tree,
                route,
                tab.header,
                PointerButton::Middle,
            ) else {
                return false;
            };
            self.tab_close_presses.insert(
                contact,
                MiddleTabPress {
                    control: id,
                    header: tab.header,
                    key: tab.row_key.clone(),
                    lease,
                },
            );
            return false;
        }
        previous.is_some_and(|previous| {
            previous.control == id
                && previous.header == tab.header
                && previous.lease.matches_input(route)
                && previous.lease.is_pointer_live(tree)
                && previous.key == tab.row_key
        }) && self
            .request_tab_close(input.tree, surface, id, target, seat, source)
            .is_some()
    }

    pub(super) fn route_tabs_close(&mut self, input: &mut RoutedInput<'_>) -> bool {
        self.update_tab_close_widths(input);
        let seat = input.seat;
        if let InputEvent::PointerUp {
            id: pointer,
            point,
            button: PointerButton::Primary,
        } = *input.event
            && input.physical_pointer
            && !input.composing
            && !input.confirmed_field_edit
            && input.tree.pointer_hover_eligible(pointer)
            && let Some(target) = input.tree.input_activation()
            && let Some(owner) = self.part_owner(target).filter(|owner| owner.part == CLOSE)
            && matches!(&self.controls[owner.control].behavior, Behavior::Tabs(tabs) if tabs.lock_close_width)
        {
            let source = input.source();
            if self
                .request_tab_close(
                    input.tree,
                    input.surface,
                    owner.control,
                    target,
                    seat,
                    source,
                )
                .is_some()
            {
                let control = &mut self.controls[owner.control];
                let strip = control.part(STRIP).unwrap_or(control.root);
                if let Behavior::Tabs(tabs) = &mut control.behavior {
                    tabs.lock_remaining_widths(input.tree, strip, target, pointer, point);
                    if tabs.close_widths.is_some() {
                        self.tab_close_width_locks
                            .entry(owner.control)
                            .or_insert(input.pointer_device);
                    }
                }
                return true;
            }
        }
        if let InputEvent::KeyDown {
            stroke,
            repeat: false,
        } = input.event
            && !input.composing
            && !input.tree.input_keymap_claimed()
            && stroke.primary_letter_for(input.tree.shortcut_platform(), b'w')
            && let Some(focus) = input.target
            && input.tree.focused_for_seat(seat) == Some(focus)
            && let Some((id, target)) = self.tab_close_shortcut_target(input.tree, focus)
        {
            let source = input.source();
            return self
                .request_tab_close(input.tree, input.surface, id, target, seat, source)
                .is_some();
        }
        if let InputEvent::KeyDown {
            stroke,
            repeat: false,
        } = input.event
            && stroke.key == KeyCode::Delete
            && let Some(target) = input.tree.input_control_key()
            && let Some(owner) = self.part_owner(target)
            && matches!(owner.part, TAB | CLOSE)
        {
            let source = input.source();
            return self
                .request_tab_close(
                    input.tree,
                    input.surface,
                    owner.control,
                    target,
                    seat,
                    source,
                )
                .is_some();
        }
        let focus = input.tree.focused_for_seat(seat);
        if focus != input.before {
            let tab_owner = |node| self.part_owner(node).filter(|part| part.part == TAB);
            let before = input.before.and_then(tab_owner);
            let after = focus.and_then(tab_owner);
            if let Some(owner) = before.filter(|owner| Some(*owner) != after) {
                self.project(input.tree, owner.control);
            }
            if let Some(owner) = after {
                self.project(input.tree, owner.control);
            }
        }
        if let Some(target) = input.tree.input_control_key()
            && let Some(owner) = self.part_owner(target).filter(|part| part.part == TAB)
            && let Behavior::Tabs(tabs) = &self.controls[owner.control].behavior
            && let Some(key) = input.key()
            && let Some(next) = tabs.navigate(input.tree, input.surface, seat, target, &key)
        {
            if input
                .tree
                .navigate_focus_for_seat(input.surface, seat, next)
                && input.tree.focused_for_seat(seat) == Some(next)
            {
                if let Behavior::Tabs(tabs) = &mut self.controls[owner.control].behavior {
                    tabs.roving = Some(next);
                }
                let source = input.source();
                self.select_focused_tab(
                    input.tree,
                    input.store,
                    owner.control,
                    EditOrigin {
                        target: next,
                        surface: input.surface,
                        seat,
                        source,
                    },
                    ChangeReason::StepKey,
                );
                self.project(input.tree, owner.control);
            }
            return true;
        }
        false
    }

    pub(super) fn cleanup_tab_presses(&mut self, input: &mut RoutedInput<'_>) {
        self.update_tab_close_widths(input);
        match *input.event {
            InputEvent::PointerCancel { id }
            | InputEvent::PointerLeave { id }
            | InputEvent::PointerUp {
                id,
                button: fret_core::PointerButton::Middle,
                ..
            } => {
                self.tab_close_presses
                    .remove(&(input.surface, (input.pointer_device, id)));
                input
                    .tree
                    .take_middle_click_for_device(input.surface, input.pointer_device, id);
            }
            InputEvent::WindowFocus(false) => {
                self.tab_close_presses
                    .retain(|&(surface, _), _| surface != input.surface);
            }
            _ => {}
        }
    }

    fn update_tab_close_widths(&mut self, input: &mut RoutedInput<'_>) {
        self.tab_close_width_locks.retain(|&id, device| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            let Behavior::Tabs(tabs) = &mut control.behavior else {
                return false;
            };
            let Some(widths) = &mut tabs.close_widths else {
                return false;
            };
            if widths.surface.node != input.surface {
                return true;
            }
            let owns_pointer = *device == input.pointer_device;
            let keep = match *input.event {
                InputEvent::WindowFocus(false) => false,
                InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } => {
                    !owns_pointer || id != widths.pointer
                }
                InputEvent::PointerMove { id, point, .. }
                | InputEvent::PointerDown { id, point, .. }
                | InputEvent::PointerUp { id, point, .. }
                    if owns_pointer && id == widths.pointer && input.physical_pointer =>
                {
                    widths.point = point;
                    widths.contains(input.tree, point)
                }
                _ => true,
            };
            if !keep {
                tabs.release_close_widths(input.tree);
            }
            keep
        });
    }

    pub(super) fn release_tab_close_widths(&mut self, tree: &mut UiTree, id: ControlId) {
        self.tab_close_width_locks.remove(&id);
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Tabs(tabs) = &mut control.behavior
        {
            tabs.release_close_widths(tree);
        }
    }

    pub(super) fn release_mount_tab_close_widths(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
    ) {
        let Some(controls) = self.mount_controls.get(&mount.root_instance()) else {
            return;
        };
        let locked: SmallVec<[_; 4]> = self
            .tab_close_width_locks
            .keys()
            .copied()
            .filter(|id| controls.ids.contains(id))
            .collect();
        for id in locked {
            self.release_tab_close_widths(tree, id);
        }
    }

    fn reconcile_tab_close_widths(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let strip = control.part(STRIP).unwrap_or(control.root);
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        tabs.sync_close_widths(tree, strip, |node| {
            self.owners
                .get(&node)
                .is_some_and(|owner| owner.control == id && owner.part == TAB)
        });
        if tabs.close_widths.is_none() {
            self.tab_close_width_locks.remove(&id);
        }
    }

    fn tab_close_shortcut_target(
        &self,
        tree: &UiTree,
        focus: NodeId,
    ) -> Option<(ControlId, NodeId)> {
        successors(Some(focus), |&node| tree.parent(node)).find_map(|node| {
            let owner = self.part_owner(node)?;
            let Behavior::Tabs(tabs) = &self.controls[owner.control].behavior else {
                return None;
            };
            let target = match owner.part {
                TAB | CLOSE => node,
                PANEL => {
                    let selected = tabs.selected_tab()?;
                    (selected.panel == Some(node)).then_some(selected.header)?
                }
                _ => return None,
            };
            Some((owner.control, target))
        })
    }

    fn select_focused_tab(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        reason: ChangeReason,
    ) {
        let Some(value) = self.focused_tab_value(tree, id, origin) else {
            return;
        };
        if let Some(key) = self.begin_edit(tree, id, origin, reason) {
            let proposal = EditProposal::absolute(value, EditPhase::Commit, reason);
            if self
                .preview_edit(tree, id, proposal)
                .and_then(|_| self.submit(tree, store, id))
                .is_none()
                && self.controls[id].edit_key() == Some(key)
            {
                self.cancel_edit(tree, id, false, reason);
            }
        }
    }

    fn focused_tab_value(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        origin: EditOrigin,
    ) -> Option<UiValue> {
        let control = &mut self.controls[id];
        if !control.writable()
            || tree.focused_for_seat(origin.seat) != Some(origin.target)
            || !tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                Interaction::Edit,
            )
        {
            return None;
        }
        let pending = control.edit_key().filter(|_| control.waiting_for_receipt());
        let accepted = control.value_state.controlled_value().accepted;
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return None;
        };
        if !tabs.automatic {
            return None;
        }
        let tab = tabs.tabs.iter().find(|tab| tab.header == origin.target)?;
        if let Some(after) = pending {
            let queued = QueuedActivation::new(
                tree,
                after,
                origin.surface,
                tab.header,
                origin.seat,
                TabActivation {
                    source: origin.source,
                    row_key: tab.row_key.clone(),
                    focus_revision: tree.focus_revision_for_seat(origin.seat),
                },
            )?;
            tabs.queued_activations
                .retain(|previous| previous.seat() != origin.seat && previous.is_live(tree));
            tabs.queued_activations.push(queued);
            return None;
        }
        let value = tab.row_key.to_value();
        (&value != accepted).then_some(value)
    }

    pub(super) fn settle_tab_activation(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        settled: EditKey,
        outcome: SettlementOutcome,
    ) {
        let Some(control) = self.controls.get_mut(settled.control) else {
            return;
        };
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let next = if tabs.automatic
            && matches!(
                outcome,
                SettlementOutcome::Applied { .. } | SettlementOutcome::Rejected
            ) {
            tabs.queued_activations.iter().rposition(|queued| {
                let seat = queued.seat();
                let target = queued.target.node;
                queued.matches_key(&settled)
                    && queued.is_live(tree)
                    && tree.focus_revision_for_seat(seat) == queued.payload.focus_revision
                    && tree.focused_for_seat(seat) == Some(target)
                    && tree.can_interact_for_seat(
                        queued.surface.node,
                        seat,
                        target,
                        Interaction::Edit,
                    )
                    && tabs
                        .tabs
                        .iter()
                        .any(|tab| tab.header == target && tab.row_key == queued.payload.row_key)
            })
        } else {
            None
        };
        let activation = next.map(|index| tabs.queued_activations.remove(index));
        tabs.queued_activations
            .retain(|queued| !queued.matches_key(&settled));
        let fallback_waiting = tabs
            .fallback_request
            .as_ref()
            .is_some_and(|fallback| fallback.requested.is_none());
        if (activation.is_some() || fallback_waiting)
            && control.draft_phase() == Some(DraftPhase::Editing)
            && matches!(
                outcome,
                SettlementOutcome::Rejected | SettlementOutcome::Superseded
            )
        {
            self.cancel_edit(tree, settled.control, false, ChangeReason::StepKey);
        }
        if let Some(queued) = activation {
            self.select_focused_tab(
                tree,
                store,
                settled.control,
                EditOrigin {
                    target: queued.target.node,
                    surface: queued.surface.node,
                    seat: queued.seat(),
                    source: queued.payload.source,
                },
                ChangeReason::StepKey,
            );
        }
    }

    pub(super) fn clear_tab_activation(&mut self, id: ControlId) {
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Tabs(tabs) = &mut control.behavior
        {
            tabs.queued_activations.clear();
        }
    }

    fn closable_tab(
        &self,
        tree: &UiTree,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
    ) -> Option<&crate::controls::tabs::Tab> {
        let Behavior::Tabs(tabs) = &self.controls[id].behavior else {
            return None;
        };
        let tab = tabs
            .tabs
            .iter()
            .find(|tab| tab.header == target || tab.close == Some(target))?;
        (tab.closable
            && tree.can_interact_for_seat(surface, seat, tab.header, Interaction::Activate)
            && tree.can_interact_for_seat(surface, seat, target, Interaction::Activate))
        .then_some(tab)
    }

    pub(super) fn request_tab_close(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let tab = self.closable_tab(tree, surface, id, target, seat)?;
        let key = tab.row_key.to_value();
        let payload = UiValue::Object(std::sync::Arc::new(
            [("key".into(), key)].into_iter().collect(),
        ));
        self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target,
                surface,
                seat,
                source,
            },
            "close",
            Some(payload),
        )
    }

    pub(super) fn sync_tabs(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.tab_close_width_locks.contains_key(&id) {
            self.reconcile_tab_close_widths(tree, id);
        }
        let control = &mut self.controls[id];
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let group_disabled = tree
            .pseudo_state(control.root)
            .contains(PseudoState::DISABLED);
        let was_disabled = std::mem::replace(&mut tabs.group_disabled, group_disabled);
        let previous_panel = tabs.active_panel();
        let topology = TabTopology::new(tree, &tabs.tabs, group_disabled);
        let available = |key: &RowKey| topology.selectable(key);
        let accepted = RowKey::from_value(control.value_state.controlled_value().accepted);
        let removed = accepted
            .as_ref()
            .filter(|key| !tabs.tabs.iter().any(|tab| &tab.row_key == *key));
        if tabs
            .fallback_request
            .as_ref()
            .is_some_and(|fallback| Some(&fallback.stale) != removed)
        {
            tabs.fallback_request = None;
        }
        if let Some(key) = removed
            && tabs.fallback_request.is_none()
            && tabs.previous_order.iter().any(|tab| &tab.row_key == key)
        {
            tabs.fallback_request = Some(FallbackRequest {
                stale: key.clone(),
                order: nearby_tabs(&tabs.previous_order, key)
                    .map(|tab| tab.row_key.clone())
                    .collect(),
                requested: None,
            });
        }
        let selection = accepted
            .as_ref()
            .and_then(available)
            .or_else(|| {
                tabs.fallback_selection(
                    accepted.as_ref(),
                    removed,
                    &tabs.previous_order,
                    tabs.recent_fallback,
                    available,
                )
            })
            .or_else(|| topology.first_selectable());
        let header = selection.map(|entry| entry.header);
        let selected = selection.map(|entry| entry.row_key.clone());
        let previous = tabs.selected_key().cloned();
        let surface = tree.interaction_root(control.root);
        let repairs: smallvec::SmallVec<[_; 2]> = tree
            .focused_seats()
            .filter_map(|(seat, node)| {
                let old = tabs
                    .previous_order
                    .iter()
                    .find(|tab| tab.owns_focus(tree, node))
                    .or_else(|| tabs.tabs.iter().find(|tab| tab.owns_focus(tree, node)))?;
                let target = if available(&old.row_key).is_none() {
                    tabs.adjacent(&old.row_key, &topology)
                        .map(|tab| tab.header)
                        .or(header)
                } else if previous.as_ref() == Some(&old.row_key)
                    && previous != selected
                    && old.panel.is_some_and(|panel| within(tree, node, panel))
                {
                    header
                } else {
                    None
                }?;
                Some((seat, target))
            })
            .collect();
        tabs.set_selected(tree, selected.as_ref());
        if was_disabled
            && !group_disabled
            && let Some(panel) = tabs
                .active_panel()
                .filter(|panel| Some(*panel) == previous_panel)
        {
            sync_panel_focus(tree, panel);
        }
        for (seat, target) in repairs {
            let _ = tree.set_focus_for_seat(surface, seat, target);
        }
        if previous != selected {
            tabs.roving = tree
                .focused()
                .filter(|&node| tabs.tabs.iter().any(|tab| tab.header == node))
                .or(header);
            if let Some(key) = selected.as_ref() {
                tabs.recent.retain(|recent| recent != key);
                tabs.recent.insert(0, key.clone());
            }
        }
        tabs.recent
            .retain(|key| tabs.tabs.iter().any(|tab| &tab.row_key == key));
        let actual = selected.as_ref().map_or(UiValue::Null, RowKey::to_value);
        let request = tabs.fallback_request.as_ref().is_some_and(|fallback| {
            fallback
                .requested
                .as_ref()
                .is_none_or(|(value, _, target)| *value != actual || !target.is_live_in(tree))
        });
        let previous_request = tabs
            .fallback_request
            .as_ref()
            .and_then(|fallback| fallback.requested.as_ref().map(|(_, key, _)| *key));
        let fallback = control.initialized
            && matches!(control.port, crate::ValuePort::Local(_))
            && control.accepted != actual;
        let revision = control.revision.wrapping_add(1);
        let indicator = control.part(INDICATOR).is_some();
        if fallback {
            self.publish_value(id, actual.clone(), revision, ChangeSource::Programmatic);
        } else if request {
            if previous_request.is_some() && self.controls[id].edit_key() == previous_request {
                self.cancel_edit(tree, id, false, ChangeReason::Programmatic);
            }
            if let Some(target) = tree.occupant_id(header.unwrap_or(self.controls[id].root))
                && let Some(key) = self.propose_tabs_value(
                    tree,
                    id,
                    EditOrigin {
                        target: target.node,
                        surface,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Programmatic,
                    },
                    &actual,
                    ChangeReason::Programmatic,
                )
                && let Behavior::Tabs(tabs) = &mut self.controls[id].behavior
                && let Some(fallback) = &mut tabs.fallback_request
            {
                fallback.requested = Some((actual, key, target));
            }
        }
        if indicator {
            self.indicators.insert(id);
        } else {
            if let Behavior::Tabs(tabs) = &mut self.controls[id].behavior {
                tabs.indicator.clear(tree);
            }
            self.indicators.remove(&id);
            self.timed.remove(&id);
        }
        self.tabs_lifecycle.insert(id);
    }

    fn propose_tabs_value(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        value: &UiValue,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        let control = &self.controls[id];
        let Behavior::Tabs(tabs) = &control.behavior else {
            return None;
        };
        if control.edit_key().is_some() {
            return None;
        }
        let writer = tabs.path_writer;
        let authority = if control.port.request_route().is_some() {
            WriterAuthority::ControlledRequest
        } else {
            writer.map_or(WriterAuthority::ReadOnly, |writer| {
                writer.authority(control.port())
            })
        };
        self.submit_queued_commit(
            tree,
            id,
            origin,
            EditProposal::absolute(value.clone(), EditPhase::Commit, reason),
            authority,
            writer.and_then(|writer| writer.vector),
        )
    }

    /// Stages a discrete commit for Data or Host to settle at the publication boundary.
    pub(super) fn submit_queued_commit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        proposal: EditProposal,
        authority: WriterAuthority,
        vector: Option<(PathId, VectorChannel)>,
    ) -> Option<EditKey> {
        let control = &self.controls[id];
        let route = control.port.route_for(authority)?;
        let root = control.root;
        let revision = control.observed_revision;
        if !control.writable()
            || !control.accepts_edit(proposal.value())
            || !tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                Interaction::Edit,
            )
        {
            return None;
        }
        let reason = proposal.reason;
        if control.draft.as_ref().is_some_and(|draft| {
            draft.phase == DraftPhase::Editing && draft.target != origin.target
        }) {
            self.cancel_edit(tree, id, false, reason);
        }
        let key = self.begin_edit(tree, id, origin, reason)?;
        self.preview_edit(tree, id, proposal)?;
        let value = self.controls[id].draft_value()?.clone();
        let draft = self.controls[id].draft.as_mut()?;
        draft.writer = Some(authority);
        let mode = draft.edit_mode(&value);
        let submitted = match route {
            WriteRoute::LocalPath(path) | WriteRoute::HostPath(path) => {
                let (path, channel) =
                    vector.map_or((path, None), |(base, channel)| (base, Some(channel)));
                let needs_lease = matches!(authority, WriterAuthority::MountedLocalPath(_));
                if needs_lease && draft.host_target.is_none() {
                    draft.address_revision = revision;
                    let baseline = draft.session.baseline().cloned().unwrap_or_default();
                    let begin =
                        draft.proposal(tree, EditPhase::Begin, EditMode::Absolute(baseline));
                    if tree.queue_path_proposal(
                        draft.control_occupant,
                        path,
                        channel,
                        origin.source,
                        begin,
                        false,
                    ) {
                        draft.host_target = Some((path, channel));
                    }
                }
                (!needs_lease || draft.host_target == Some((path, channel)))
                    && tree.queue_path_proposal(
                        draft.control_occupant,
                        path,
                        channel,
                        origin.source,
                        draft.proposal(tree, EditPhase::Commit, mode),
                        draft.host_target.is_some(),
                    )
            }
            _ => route.dispatch_proposal(
                tree,
                root,
                fret_core::input::AuthoredEventInput {
                    payload: Some(value),
                    source_kind: origin.source,
                    seat: origin.seat,
                    surface: draft.surface,
                    tx: TransactionId(key.tx),
                    point: None,
                    command_context: None,
                },
                draft.proposal(tree, EditPhase::Commit, mode),
            ),
        };
        if !submitted {
            self.cancel_edit(tree, id, false, reason);
            return None;
        }
        self.mark_submitted(tree, id)
    }

    fn sync_accessibility_tab_focus(&mut self, tree: &mut UiTree) {
        let Some(header) = tree.focused().filter(|&node| {
            tree.focus_cause() == fret_core::behaviors::FocusCause::Accessibility
                && tree
                    .state_attr(node, "data-a11y-tab-focus-request")
                    .is_some()
        }) else {
            return;
        };
        let channel = tree.intern_state_attr_channel("accesskit-tab-focus");
        tree.set_state_attr(header, channel, "data-a11y-tab-focus-request", None);
        let Some(owner) = self.part_owner(header).filter(|owner| owner.part == TAB) else {
            return;
        };
        let id = owner.control;
        let surface = tree
            .focus_surface(SeatId::PRIMARY)
            .unwrap_or_else(|| tree.interaction_root(header));
        let origin = EditOrigin {
            target: header,
            surface,
            seat: SeatId::PRIMARY,
            source: ChangeSource::Programmatic,
        };
        if let Some(value) = self.focused_tab_value(tree, id, origin) {
            if matches!(self.controls[id].port, crate::ValuePort::Local(_)) {
                let revision = self.controls[id].revision().wrapping_add(1);
                self.publish_value_with_reason(
                    id,
                    value,
                    revision,
                    ChangeSource::Programmatic,
                    ChangeReason::TriggerToggle,
                );
            } else {
                self.propose_tabs_value(tree, id, origin, &value, ChangeReason::TriggerToggle);
            }
        }
        self.project(tree, id);
    }

    pub(super) fn stage_tabs_candidate(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ControllerCandidate<'_>,
        edits: &mut ControllerProjections<'_>,
    ) {
        let previous = candidate.previous();
        if let Some(owner) = previous.and_then(|node| self.part_owner(node))
            && owner.part == PANEL
            && self.control_owned_by(owner.control, mount.root_instance())
            && matches!(&self.controls[owner.control].behavior, Behavior::Tabs(tabs)
                if tabs.lifecycle == KeepLifecycle::Destroy)
        {
            edits.children_mounted_if_unset(true);
        }
        if candidate.tag() != crate::controls::tabs::SPEC.tag {
            return;
        }
        let control = previous
            .and_then(|node| self.mount_control(mount.root_instance(), node))
            .and_then(|id| self.controls.get(id))
            .filter(|control| control.spec.kind == crate::ControlKind::Tabs);
        let tabs = control.and_then(|control| match &control.behavior {
            Behavior::Tabs(tabs) => Some(tabs.as_ref()),
            _ => None,
        });
        let destroy = candidate
            .property(store, "keep-lifecycle")
            .and_then(|value| value.as_str().map(|lifecycle| lifecycle == "destroy"))
            .unwrap_or_default();
        if !destroy && tabs.is_none_or(|tabs| tabs.lifecycle != KeepLifecycle::Destroy) {
            return;
        }
        let mut panels = SmallVec::<[_; 4]>::new();
        let mut headers = SmallVec::<[(RowKey, bool); 4]>::new();
        for part in candidate.owned_parts(tree, mount) {
            if part.is_part(PANEL.0) {
                panels.push(part);
            } else if destroy
                && part.is_part(TAB.0)
                && let Some(key) = candidate_tab_key(store, &part)
                && !headers.iter().any(|(seen, _)| *seen == key)
            {
                let enabled =
                    !matches!(part.property(store, "disabled"), Some(UiValue::Bool(true)))
                        && !matches!(
                            part.property(store, "aria-hidden"),
                            Some(UiValue::Bool(true))
                        )
                        && !part.property(store, "display").is_some_and(|display| {
                            matches!(display.as_str(), Some("none" | "contents"))
                        });
                headers.push((key, enabled));
            }
        }
        if !destroy {
            for panel in &panels {
                edits.children_mounted_for(panel, true);
            }
            return;
        }
        let value = candidate_tabs_value(store, candidate, control);
        let accepted = RowKey::from_value(&value);
        let available = |key: &RowKey| {
            headers
                .iter()
                .find_map(|(header, enabled)| (header == key && *enabled).then_some(header))
        };
        let recent_fallback = candidate
            .property(store, "selection-fallback")
            .is_some_and(|value| value.as_str() == Some("recent"));
        let selected = accepted
            .as_ref()
            .and_then(available)
            .or_else(|| {
                let tabs = tabs?;
                let removed = accepted
                    .as_ref()
                    .filter(|key| !headers.iter().any(|(header, _)| header == *key));
                tabs.fallback_selection(
                    accepted.as_ref(),
                    removed,
                    &tabs.tabs,
                    recent_fallback,
                    available,
                )
            })
            .or_else(|| {
                headers
                    .iter()
                    .find_map(|(key, enabled)| enabled.then_some(key))
            });
        let mut selected_panel = false;
        for panel in &panels {
            let active = !selected_panel
                && selected
                    .is_some_and(|key| candidate_tab_key(store, panel).as_ref() == Some(key));
            selected_panel |= active;
            edits.children_mounted_for(panel, active);
        }
    }

    pub(super) fn sync_tabs_mount(&mut self, mount: &MountedBlueprint, store: &mut DataStore) {
        let mut pending = std::mem::take(&mut self.tabs_lifecycle);
        pending.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            if !mount.is_live_node(control.root) {
                return true;
            }
            let root = control.root;
            let trigger = control.part(TRIGGER);
            if let Behavior::Choices(choices) = &mut control.behavior {
                choices.sync_press_binding(mount, store, root, trigger);
                return false;
            }
            let Behavior::Tabs(tabs) = &control.behavior else {
                return false;
            };
            let active = tabs.active_panel();
            for panel in control
                .parts
                .iter()
                .filter(|part| part.owner.part == crate::registry::PANEL)
            {
                let selected = Some(panel.node) == active;
                let bindings = match tabs.lifecycle {
                    KeepLifecycle::Keep => SubtreeBindings::KeepActive,
                    KeepLifecycle::Release if !selected => SubtreeBindings::Suspend,
                    _ => SubtreeBindings::FollowVisibility,
                };
                mount.set_subtree_bindings(store, panel.node, bindings);
            }
            false
        });
        self.tabs_lifecycle = pending;
    }

    pub(super) fn sync_changed_tab_panels(&self, tree: &mut UiTree, delta: &MountDelta) {
        if self.tabs_count == 0 {
            return;
        }
        let mut panels = rustc_hash::FxHashSet::default();
        for &node in delta
            .spawned
            .iter()
            .chain(&delta.props_changed)
            .chain(&delta.reordered)
            .chain(&delta.dirty_parents)
        {
            for ancestor in successors(Some(node), |&node| tree.parent(node)) {
                let Some(owner) = self
                    .part_owner(ancestor)
                    .filter(|owner| owner.part == PANEL)
                else {
                    continue;
                };
                if let Behavior::Tabs(tabs) = &self.controls[owner.control].behavior
                    && tabs.active_panel() == Some(ancestor)
                {
                    panels.insert(ancestor);
                }
            }
        }
        for panel in panels {
            sync_panel_focus(tree, panel);
        }
    }

    /// Reconciles controller geometry after the caller completes layout.
    pub fn sync_layout(&mut self, tree: &mut UiTree) {
        self.sync_control_layout(tree, None);
    }

    /// Reconciles controller geometry with the text cache used for layout.
    /// Use this after text layout to include elided text in tooltip overflow checks.
    pub fn sync_layout_with_text(&mut self, tree: &mut UiTree, text: &mut TextLayoutCache) {
        self.sync_control_layout(tree, Some(text));
    }

    fn sync_control_layout(&mut self, tree: &mut UiTree, text: Option<&mut TextLayoutCache>) {
        self.sync_control_geometry(tree, text);
        self.sync_control_hover_after_layout(tree);
    }

    pub(crate) fn sync_control_geometry(
        &mut self,
        tree: &mut UiTree,
        text: Option<&mut TextLayoutCache>,
    ) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.sync_range_layout(tree);
        self.sync_choice_credentials(tree);
        self.reconcile_number_step_holds(tree);
        self.sync_tree_view_focus(tree);
        self.sync_accessibility_tab_focus(tree);
        self.sync_tooltip_truncation(tree, text);
        self.sync_overlay_anchors(tree, None);
    }

    pub(crate) fn sync_control_hover_after_layout(&mut self, tree: &mut UiTree) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.reconcile_menu_pointer_focus(tree);
        self.sync_paused_toasts(tree);
        let locked: SmallVec<[_; 4]> = self.tab_close_width_locks.keys().copied().collect();
        for id in locked {
            if matches!(&self.controls[id].behavior, Behavior::Tabs(tabs)
                if tabs.close_widths.as_ref().is_some_and(|widths| widths.contains(tree, widths.point)))
            {
                self.reconcile_tab_close_widths(tree, id);
            } else {
                self.release_tab_close_widths(tree, id);
            }
        }
        let indicators: smallvec::SmallVec<[_; 4]> = self.indicators.iter().copied().collect();
        for id in indicators {
            self.sync_indicator(tree, id);
        }
    }

    fn sync_indicator(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Some(node) = control.part(INDICATOR) else {
            return;
        };
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let header = tabs.selected_tab().map(|tab| tab.header);
        let valid = header
            .and_then(|header| {
                tabs.indicator
                    .sync_target(tree, node, header, tabs.orientation)
            })
            .is_some();
        tree.set_control_hidden(node, !valid);
        if !valid {
            tabs.indicator.clear(tree);
        }
        if tabs.indicator.moving() {
            if !self
                .timed
                .schedule_motion(tree, id, node, WakeReason::Animation)
            {
                tabs.indicator.settle();
            }
        } else {
            self.timed.remove(&id);
        }
        tabs.indicator.apply_paint(tree, node);
    }

    pub(super) fn advance_tabs(&mut self, tree: &mut UiTree, id: ControlId, elapsed: Duration) {
        let control = &mut self.controls[id];
        let node = control.part(INDICATOR);
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let Some(node) =
            node.filter(|&node| tabs.indicator.valid(tree, node) && tree.is_painted(node))
        else {
            tabs.indicator.clear(tree);
            self.timed.remove(&id);
            return;
        };
        if tree.reduced_motion() {
            tabs.indicator.settle();
        } else {
            tabs.indicator.advance(elapsed);
        }
        tabs.indicator.apply_paint(tree, node);
        if !tabs.indicator.moving() {
            self.timed.remove(&id);
        }
    }
}

fn candidate_tab_key(store: &mut DataStore, part: &ControllerCandidate<'_>) -> Option<RowKey> {
    part.property(store, "item-key")
        .as_ref()
        .and_then(RowKey::from_value)
        .or_else(|| part.key().map(RowKey::from))
}

fn candidate_tabs_value(
    store: &mut DataStore,
    candidate: &ControllerCandidate<'_>,
    previous: Option<&ControlState>,
) -> UiValue {
    let write = candidate.write_binding("value");
    let read = candidate.read_binding("value");
    let bound = write
        .filter(|write| store.origin(write.path) == Some(PathOrigin::Local))
        .map(|write| store.public_value(write.path).cloned().unwrap_or_default())
        .or_else(|| candidate.property(store, "value"));
    let local = bound.is_none();
    let authored = bound
        .or_else(|| candidate.property(store, "default-value"))
        .unwrap_or_default();
    let same_read = |port: &ReadPort| match port {
        ReadPort::Literal => read.is_none(),
        ReadPort::Binding(binding) => read == Some(binding),
    };
    previous
        .filter(|control| match control.port() {
            ValuePort::Local(_) => local && (control.local_edited || control.observed == authored),
            ValuePort::Controlled { read, .. } | ValuePort::AuthoredControlled { read, .. } => {
                !local && write.is_none() && same_read(read) && control.observed == authored
            }
            ValuePort::TwoWay { read, write: prior } => {
                write == Some(*prior) && same_read(read) && control.observed == authored
            }
        })
        .map_or(authored, |control| control.accepted_value().clone())
}
