use std::{iter::successors, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, CollectionTopology, EditPhase, InputEvent, ItemEligibility,
    KeyCode, NavDirection, NodeId, PointerId, SeatId, UiTree,
    behaviors::{Interaction, KeepLifecycle, selection::LinearNavDelegate},
    input::TransactionId,
    semantics::Orientation,
};
use fret_data::{
    DataStore, PathId, UiValue, WriterAuthority,
    expr::VectorChannel,
    patch::{MountDelta, MountedBlueprint, SubtreeBindings},
};

use super::{BaseRuntime, RoutedInput, rtl, within};
use crate::{
    ControlId, DraftPhase, EditKey, EditOrigin, EditProposal, RowKey,
    controls::{
        Behavior,
        tabs::{FallbackRequest, QueuedActivation, TabTopology, Tabs, sync_panel_focus},
    },
    port::WriteRoute,
    registry::{CLOSE, INDICATOR, PANEL, TAB, TRIGGER},
    write::InFlightWrite,
};

struct HeaderTopology<'nodes, I> {
    tree: &'nodes UiTree,
    surface: NodeId,
    seat: SeatId,
    order: I,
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
        KeyCode::Arrow(NavDirection::Left) if rtl(tree, current) => {
            &KeyCode::Arrow(NavDirection::Right)
        }
        KeyCode::Arrow(NavDirection::Right) if rtl(tree, current) => {
            &KeyCode::Arrow(NavDirection::Left)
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
    pub(super) fn route_tabs_close(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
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
                    None,
                );
                self.project(input.tree, owner.control);
            }
            return true;
        }
        match *input.event {
            InputEvent::PointerCancel { id } => {
                self.cancel_tab_press(id);
            }
            InputEvent::WindowFocus(false) => {
                let affected: smallvec::SmallVec<[_; 2]> = self
                    .tab_close_presses
                    .iter()
                    .filter_map(|(&pointer, &(id, ..))| {
                        let Behavior::Tabs(tabs) = &self.controls.get(id)?.behavior else {
                            return None;
                        };
                        (tabs.press_keys.get(&pointer)?.0 == input.surface).then_some(pointer)
                    })
                    .collect();
                for pointer in affected {
                    self.cancel_tab_press(pointer);
                }
            }
            _ => {}
        }
        false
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
        after: Option<EditKey>,
    ) {
        let Some(value) = self.focused_tab_value(tree, id, origin) else {
            return;
        };
        if let Some(after) = after
            && self.controls[id].edit_key() == Some(after)
        {
            // Rejection reopens the previous draft. Its receipt must stay retired
            // once a distinct activation is ready to replace it.
            self.cancel_edit(tree, id, false, reason);
        }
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
            tabs.queued_activation = Some(QueuedActivation {
                after,
                origin,
                key: tab.row_key.clone(),
                header: tree.occupant_id(tab.header)?,
                surface: tree.occupant_id(origin.surface)?,
            });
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
    ) {
        let control = &mut self.controls[settled.control];
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let Some(queued) = tabs
            .queued_activation
            .take_if(|queued| queued.after == settled)
        else {
            return;
        };
        if !queued.header.is_live_in(tree)
            || !queued.surface.is_live_in(tree)
            || !tabs
                .tabs
                .iter()
                .any(|tab| tab.header == queued.origin.target && tab.row_key == queued.key)
        {
            return;
        }
        self.select_focused_tab(
            tree,
            store,
            settled.control,
            queued.origin,
            ChangeReason::StepKey,
            Some(settled),
        );
    }

    pub(super) fn clear_tab_activation(&mut self, id: ControlId) {
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Tabs(tabs) = &mut control.behavior
        {
            tabs.queued_activation = None;
        }
    }

    fn cancel_tab_press(&mut self, pointer: PointerId) {
        if let Some((id, ..)) = self.tab_close_presses.remove(&pointer)
            && let Some(control) = self.controls.get_mut(id)
            && let Behavior::Tabs(tabs) = &mut control.behavior
        {
            tabs.press_keys.remove(&pointer);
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
        let control = &mut self.controls[id];
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let restored = tree.take_logical_focus_restores(|owner| owner == control.root);
        let topology = TabTopology::new(tree, &tabs.tabs);
        let available = |key: &RowKey| topology.selectable(key);
        let adjacent = |key: &RowKey| {
            let index = tabs
                .previous_order
                .iter()
                .position(|tab| &tab.row_key == key)?;
            tabs.previous_order[index + 1..]
                .iter()
                .chain(tabs.previous_order[..index].iter().rev())
                .find_map(|candidate| available(&candidate.row_key))
        };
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
            && let Some(index) = tabs
                .previous_order
                .iter()
                .position(|tab| &tab.row_key == key)
        {
            tabs.fallback_request = Some(FallbackRequest {
                stale: key.clone(),
                order: tabs.previous_order[index + 1..]
                    .iter()
                    .chain(tabs.previous_order[..index].iter().rev())
                    .map(|tab| tab.row_key.clone())
                    .collect(),
                requested: None,
            });
        }
        let selection = accepted
            .as_ref()
            .and_then(available)
            .or_else(|| {
                tabs.recent_fallback
                    .then(|| tabs.recent.iter().find_map(&available))
                    .flatten()
            })
            .or_else(|| {
                tabs.fallback_request
                    .as_ref()
                    .and_then(|fallback| fallback.order.iter().find_map(&available))
            })
            .or_else(|| {
                tabs.selected_key()
                    .filter(|selected| Some(*selected) == accepted.as_ref())
                    .and_then(adjacent)
            })
            .or_else(|| tabs.selected_key().and_then(available))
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
                    adjacent(&old.row_key).map(|tab| tab.header).or(header)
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
        let logical_repairs: smallvec::SmallVec<[_; 2]> = restored
            .into_iter()
            .filter(|request| request.is_current(tree))
            .map(|request| {
                let key = RowKey::from_focus_key(&request.key);
                let target = key
                    .as_ref()
                    .and_then(available)
                    .and_then(|tab| {
                        if request.previous_parent.as_deref() == Some(CLOSE.0) && tab.closable {
                            tab.close
                        } else {
                            Some(tab.header)
                        }
                    })
                    .or_else(|| key.as_ref().and_then(adjacent).map(|tab| tab.header))
                    .or(header);
                (request.surface, request.seat, target)
            })
            .collect();
        tabs.set_selected(tree, selected.as_ref());
        for (surface, seat, target) in logical_repairs {
            if let Some(target) = target {
                let _ = tree.set_focus_for_seat(surface, seat, target);
            } else {
                tree.clear_focus_for_seat(seat);
            }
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
                writer.authority(control.port(), self.transactional_row_source)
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
        let draft = self.controls[id].draft.as_mut()?;
        draft.writer = Some(authority);
        let proposal = draft.proposal(tree, EditPhase::Commit, draft.mode.clone());
        let submitted = match route {
            WriteRoute::LocalPath(path) | WriteRoute::HostPath(path) => {
                let (path, channel) =
                    vector.map_or((path, None), |(base, channel)| (base, Some(channel)));
                tree.queue_path_proposal(
                    draft.control_occupant,
                    path,
                    channel,
                    origin.source,
                    proposal,
                    false,
                )
            }
            _ => route.dispatch_proposal(
                tree,
                root,
                fret_core::input::AuthoredEventInput {
                    payload: Some(draft.value.clone()),
                    source_kind: origin.source,
                    seat: origin.seat,
                    surface: draft.surface,
                    tx: TransactionId(key.tx),
                    point: None,
                    command_context: None,
                },
                proposal,
            ),
        };
        if !submitted {
            self.cancel_edit(tree, id, false, reason);
            return None;
        }
        draft.phase = DraftPhase::Settling;
        self.controls[id].issue = None;
        self.in_flight_writes.push(InFlightWrite {
            key,
            expected: self.controls[id].draft.as_ref()?.value.clone(),
            submitted_frame: self.frame,
            acknowledged_revision: None,
        });
        tree.request_anim_frame(root);
        Some(key)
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

    pub(super) fn sync_tabs_mount(
        &mut self,
        mount: &mut MountedBlueprint,
        store: &mut DataStore,
    ) -> bool {
        let mut changed = false;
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
                changed |= mount.set_subtree_bindings(store, panel.node, bindings);
                changed |= mount.set_children_mounted(
                    store,
                    panel.node,
                    selected || tabs.lifecycle != KeepLifecycle::Destroy,
                );
            }
            false
        });
        self.tabs_lifecycle = pending;
        changed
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
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.sync_range_layout(tree);
        self.sync_choice_credentials(tree);
        self.sync_accessibility_tab_focus(tree);
        self.sync_overlay_anchors(tree, None);
        self.reconcile_menu_pointer_focus(tree);
        self.sync_paused_toasts(tree);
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
            .and_then(|header| tabs.indicator.update(tree, node, header, tabs.orientation))
            .is_some();
        tree.set_control_hidden(node, !valid);
        if valid {
            tabs.indicator.apply(tree, node);
        } else {
            tabs.indicator.clear();
        }
        if tabs.indicator.moving() {
            if self.timed.insert(tree, id, control.root) {
                tree.request_anim_frame(node);
            } else {
                tabs.indicator.advance(Duration::MAX);
                tabs.indicator.apply(tree, node);
            }
        } else {
            self.timed.remove(&id);
        }
    }

    pub(super) fn advance_tabs(&mut self, tree: &mut UiTree, id: ControlId, elapsed: Duration) {
        let Behavior::Tabs(tabs) = &mut self.controls[id].behavior else {
            return;
        };
        tabs.indicator.advance(elapsed);
        self.sync_indicator(tree, id);
    }
}
