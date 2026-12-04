use std::{iter::successors, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, NodeId, PointerButton,
    PointerId, SeatId, UiAction, UiTree,
    behaviors::{Interaction, KeepLifecycle},
    input::TransactionId,
};
use fret_data::{
    DataStore, UiValue,
    patch::{MountedBlueprint, SubtreeBindings},
};

use super::{BaseRuntime, RoutedInput, within};
use crate::{
    ControlEvent, ControlId, ControlInput, DraftPhase, EditKey, EditOrigin, EditProposal,
    ValuePort,
    controls::{
        Behavior,
        tabs::{FallbackRequest, enabled},
    },
    registry::{CLOSE, INDICATOR, TAB, TRIGGER},
    write::InFlightWrite,
};

impl BaseRuntime {
    pub(super) fn route_tabs_close(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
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
        if let Some(focused) = input
            .tree
            .focused_for_seat(seat)
            .filter(|&node| Some(node) != input.before)
            && let Some(owner) = self.part_owner(focused).filter(|part| part.part == TAB)
            && let Behavior::Tabs(tabs) = &mut self.controls[owner.control].behavior
        {
            tabs.roving = Some(focused);
            if matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Tab)
            {
                self.select_focused_tab(input, owner.control, focused);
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
                self.select_focused_tab(input, owner.control, next);
                self.project(input.tree, owner.control);
            }
            return true;
        }
        let (pointer, point) = match *input.event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Middle,
                point,
            }
            | InputEvent::PointerUp {
                id,
                button: PointerButton::Middle,
                point,
            } => (id, point),
            InputEvent::PointerCancel { id } => {
                self.take_tab_press_key(id);
                return false;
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
                    self.take_tab_press_key(pointer);
                }
                return false;
            }
            _ => return false,
        };
        let previous = self.take_tab_press_key(pointer);
        let hit = input.tree.hit_test(input.surface, point);
        let Some((id, target)) =
            successors(hit, |&node| input.tree.parent(node)).find_map(|node| {
                let owner = self.part_owner(node)?;
                matches!(owner.part, TAB | CLOSE).then_some((owner.control, node))
            })
        else {
            return false;
        };
        let Some(tab) = self.closable_tab(input.tree, input.surface, id, target, seat) else {
            return false;
        };
        let press = (id, tab.header, input.tree.semantics_id(tab.header));
        if matches!(input.event, InputEvent::PointerDown { .. }) {
            let key = tab.key.clone();
            self.tab_close_presses.insert(pointer, press);
            if let Behavior::Tabs(tabs) = &mut self.controls[id].behavior {
                tabs.press_keys
                    .insert(pointer, (input.surface, press.1, key));
            }
            return false;
        }
        previous.is_some_and(|(credential, surface, key)| {
            credential == press && surface == input.surface && key == tab.key
        }) && self
            .request_tab_close(input.tree, input.surface, id, target, seat, input.source())
            .is_some()
    }

    fn select_focused_tab(&mut self, input: &mut RoutedInput<'_>, id: ControlId, header: NodeId) {
        let control = &self.controls[id];
        let Behavior::Tabs(tabs) = &control.behavior else {
            return;
        };
        let seat = input.event.seat();
        if !tabs.automatic || input.tree.focused_for_seat(seat) != Some(header) {
            return;
        }
        let Some(tab) = tabs.tabs.iter().find(|tab| tab.header == header) else {
            return;
        };
        if tabs.selected.as_ref() == Some(&tab.key) || control.waiting_for_receipt() {
            return;
        }
        let value = UiValue::from(tab.key.as_str());
        let source = input.source();
        self.handle_with_reason(
            input.tree,
            input.store,
            input.surface,
            ControlInput {
                target: header,
                seat,
                source,
                event: ControlEvent::Commit(value),
            },
            ChangeReason::StepKey,
        );
    }

    fn take_tab_press_key(
        &mut self,
        pointer: PointerId,
    ) -> Option<((ControlId, NodeId, u64), NodeId, smol_str::SmolStr)> {
        let credential = self.tab_close_presses.remove(&pointer)?;
        let Behavior::Tabs(tabs) = &mut self.controls.get_mut(credential.0)?.behavior else {
            return None;
        };
        let (surface, _, key) = tabs.press_keys.remove(&pointer)?;
        Some((credential, surface, key))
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
        let key = UiValue::from(tab.key.as_str());
        let payload = match self.control_action_route(id, target, "close")?.1 {
            fret_data::patch::EventRoute::Authored(_) => UiValue::Object(std::sync::Arc::new(
                [("key".into(), key)].into_iter().collect(),
            )),
            fret_data::patch::EventRoute::Legacy(_) => key,
        };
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
        let available = |key: &str| {
            tabs.tabs
                .iter()
                .find(|tab| tab.key == key && enabled(tree, tab.header))
        };
        let adjacent = |key: &str| {
            let index = tabs.previous_order.iter().position(|tab| tab.key == key)?;
            tabs.previous_order[index + 1..]
                .iter()
                .chain(tabs.previous_order[..index].iter().rev())
                .find_map(|candidate| available(&candidate.key))
        };
        let accepted = control.value_state.accepted.as_str();
        let removed = accepted.filter(|key| !tabs.tabs.iter().any(|tab| tab.key.as_str() == *key));
        if tabs
            .fallback_request
            .as_ref()
            .is_some_and(|fallback| Some(fallback.stale.as_str()) != removed)
        {
            tabs.fallback_request = None;
        }
        if let Some(key) = removed
            && tabs.fallback_request.is_none()
            && let Some(index) = tabs.previous_order.iter().position(|tab| tab.key == key)
        {
            tabs.fallback_request = Some(FallbackRequest {
                stale: key.into(),
                order: tabs.previous_order[index + 1..]
                    .iter()
                    .chain(tabs.previous_order[..index].iter().rev())
                    .map(|tab| tab.key.clone())
                    .collect(),
                requested: None,
            });
        }
        let selection = control
            .value_state
            .accepted
            .as_str()
            .and_then(available)
            .or_else(|| {
                tabs.recent_fallback
                    .then(|| tabs.recent.iter().find_map(|key| available(key)))
                    .flatten()
            })
            .or_else(|| {
                tabs.fallback_request
                    .as_ref()
                    .and_then(|fallback| fallback.order.iter().find_map(|key| available(key)))
            })
            .or_else(|| {
                tabs.selected
                    .as_deref()
                    .filter(|selected| Some(*selected) == accepted)
                    .and_then(adjacent)
            })
            .or_else(|| tabs.selected.as_deref().and_then(available))
            .or_else(|| tabs.tabs.iter().find(|tab| enabled(tree, tab.header)));
        let header = selection.map(|entry| entry.header);
        let selected = selection.map(|entry| entry.key.clone());
        let previous = std::mem::replace(&mut tabs.selected, selected.clone());
        let surface = tree.interaction_root(control.root);
        let repairs: smallvec::SmallVec<[_; 2]> = tree
            .focused_seats()
            .filter_map(|(seat, node)| {
                let old = tabs
                    .previous_order
                    .iter()
                    .find(|tab| tab.owns_focus(tree, node))
                    .or_else(|| tabs.tabs.iter().find(|tab| tab.owns_focus(tree, node)))?;
                let target = if available(&old.key).is_none() {
                    adjacent(&old.key).map(|tab| tab.header).or(header)
                } else if previous.as_ref() == Some(&old.key)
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
                let target = available(&request.key)
                    .and_then(|tab| {
                        if request.previous_parent.as_deref() == Some(CLOSE.0) && tab.closable {
                            tab.close
                        } else {
                            Some(tab.header)
                        }
                    })
                    .or_else(|| adjacent(&request.key).map(|tab| tab.header))
                    .or(header);
                (request.surface, request.seat, target)
            })
            .collect();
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
            .retain(|key| tabs.tabs.iter().any(|tab| &tab.key == key));
        let actual = selected.as_deref().map_or(UiValue::Null, UiValue::from);
        let request = tabs.fallback_request.as_ref().is_some_and(|fallback| {
            fallback
                .requested
                .as_ref()
                .is_none_or(|(value, _)| *value != actual)
        });
        let previous_request = tabs
            .fallback_request
            .as_ref()
            .and_then(|fallback| fallback.requested.as_ref().map(|(_, key)| *key));
        let fallback = control.initialized
            && matches!(control.port, ValuePort::Local(_))
            && control.accepted != actual;
        let revision = control.revision.wrapping_add(1);
        let indicator = control.part(INDICATOR).is_some();
        if fallback {
            self.publish_value(id, actual.clone(), revision, ChangeSource::Programmatic);
        } else if request {
            if previous_request.is_some() && self.controls[id].edit_key() == previous_request {
                self.cancel_edit(tree, id, false, ChangeReason::Programmatic);
            }
            if let Some(key) =
                self.propose_tabs_value(tree, id, surface, &actual, ChangeReason::Programmatic)
                && let Behavior::Tabs(tabs) = &mut self.controls[id].behavior
                && let Some(fallback) = &mut tabs.fallback_request
            {
                fallback.requested = Some((actual, key));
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
        surface: NodeId,
        value: &UiValue,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        let control = &self.controls[id];
        let port = control.port.clone();
        let root = control.root;
        let source_kind = ChangeSource::Programmatic;
        let seat = SeatId::PRIMARY;
        if control.edit_key().is_some()
            || !control.writable()
            || !tree.can_interact_for_seat(surface, seat, root, Interaction::Edit)
        {
            return None;
        }
        let key = self.begin_edit(
            tree,
            id,
            EditOrigin {
                target: root,
                surface,
                seat,
                source: source_kind,
            },
            reason,
        )?;
        self.preview_edit(
            tree,
            id,
            EditProposal::absolute(value.clone(), EditPhase::Commit, reason),
        )?;
        let surface = tree.surface_origin(surface);
        let tx = TransactionId(key.tx);
        let submitted = match port {
            ValuePort::TwoWay { write, .. } => tree.try_emit_action(UiAction::SetPath {
                source: root,
                path: write.path,
                mode: EditMode::Absolute(value.clone()),
                phase: EditPhase::Commit,
                source_kind,
                reason,
                seat,
                surface,
                tx,
                channel: None,
            }),
            _ => port.request_route()?.dispatch_request(
                tree,
                root,
                fret_core::input::AuthoredEventInput {
                    payload: Some(value.clone()),
                    source_kind,
                    seat,
                    surface,
                    tx,
                    point: None,
                    command_context: None,
                },
            ),
        };
        if !submitted {
            self.cancel_edit(tree, id, false, reason);
            return None;
        }
        self.controls[id].draft.as_mut()?.phase = DraftPhase::Settling;
        self.in_flight_writes.push(InFlightWrite {
            key,
            expected: value.clone(),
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
        let control = &mut self.controls[id];
        let waiting = control.waiting_for_receipt();
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        if !tabs.automatic || !control.value_state.port.writable() {
            return;
        }
        tabs.roving = Some(header);
        let Some(tab) = tabs.tabs.iter().find(|tab| tab.header == header) else {
            return;
        };
        if tabs.selected.as_ref() == Some(&tab.key) || waiting {
            return;
        }
        let surface = tree
            .focus_surface(SeatId::PRIMARY)
            .unwrap_or_else(|| tree.interaction_root(header));
        if !tree.can_interact_in(surface, header, Interaction::Edit) {
            return;
        }
        let value = UiValue::from(tab.key.as_str());
        if matches!(control.port, ValuePort::Local(_)) {
            let revision = control.revision().wrapping_add(1);
            self.publish_value_with_reason(
                id,
                value,
                revision,
                ChangeSource::Programmatic,
                ChangeReason::TriggerToggle,
            );
        } else {
            self.propose_tabs_value(tree, id, surface, &value, ChangeReason::TriggerToggle);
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
            let active = tabs
                .selected
                .as_deref()
                .and_then(|active| tabs.tabs.iter().find(|tab| tab.key == active))
                .and_then(|tab| tab.panel);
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

    /// Reconciles controller geometry after the caller completes layout.
    pub fn sync_layout(&mut self, tree: &mut UiTree) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.sync_range_layout(tree);
        self.sync_choice_credentials(tree);
        self.sync_accessibility_tab_focus(tree);
        self.sync_overlay_anchors(tree, None);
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
        let header = tabs
            .selected
            .as_deref()
            .and_then(|key| tabs.tabs.iter().find(|tab| tab.key == key))
            .map(|tab| tab.header);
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
