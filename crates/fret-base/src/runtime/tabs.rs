use std::{iter::successors, time::Duration};

use fret_core::{
    ChangeSource, InputEvent, NodeId, PointerButton, SeatId, UiTree,
    behaviors::{Interaction, KeepLifecycle},
};
use fret_data::{
    DataStore, UiValue,
    patch::{MountedBlueprint, SubtreeBindings},
};

use super::{BaseRuntime, RoutedInput, within};
use crate::{
    ControlId, EditKey, ValuePort,
    controls::{Behavior, tabs::enabled},
    registry::{CLOSE, INDICATOR, TAB},
};

impl BaseRuntime {
    pub(super) fn route_tabs_close(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let pointer = match *input.event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Middle,
                ..
            }
            | InputEvent::PointerUp {
                id,
                button: PointerButton::Middle,
                ..
            } => id,
            InputEvent::PointerCancel { id } => {
                self.tab_close_presses.remove(&id);
                return false;
            }
            InputEvent::WindowFocus(false) => {
                self.tab_close_presses.clear();
                return false;
            }
            _ => return false,
        };
        let previous = self.tab_close_presses.remove(&pointer);
        let seat = input.event.seat();
        let Some((id, target)) = successors(input.target, |&node| input.tree.parent(node))
            .find_map(|node| {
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
            self.tab_close_presses.insert(pointer, press);
            return false;
        }
        previous == Some(press)
            && self
                .request_tab_close(input.tree, input.surface, id, target, seat, input.source())
                .is_some()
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
        self.emit_control_action(
            tree,
            id,
            target,
            surface,
            seat,
            source,
            "close",
            Some(UiValue::from(tab.key.as_str())),
        )
    }

    pub(super) fn sync_tabs(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Tabs(tabs) = &mut control.behavior else {
            return;
        };
        let available = |key: &str| {
            tabs.tabs
                .iter()
                .find(|tab| tab.key == key && enabled(tree, tab.header))
        };
        let selection = control
            .value_state
            .accepted
            .as_str()
            .and_then(available)
            .or_else(|| tabs.recent.iter().find_map(|key| available(key)))
            .or_else(|| tabs.tabs.iter().find(|tab| enabled(tree, tab.header)));
        let header = selection.map(|entry| entry.header);
        let selected = selection.map(|entry| entry.key.clone());
        let previous = std::mem::replace(&mut tabs.selected, selected.clone());
        if previous != selected {
            if let Some(header) = header {
                if let Some(panel) = previous
                    .as_deref()
                    .and_then(|key| tabs.tabs.iter().find(|tab| tab.key == key))
                    .and_then(|tab| tab.panel)
                {
                    let focused: smallvec::SmallVec<[_; 2]> = tree
                        .focused_seats()
                        .filter(|(_, node)| within(tree, *node, panel))
                        .map(|(seat, _)| seat)
                        .collect();
                    let surface = tree.interaction_root(control.root);
                    for seat in focused {
                        let _ = tree.set_focus_for_seat(surface, seat, header);
                    }
                }
                tabs.roving = Some(header);
            }
            if let Some(key) = selected.as_ref() {
                tabs.recent.retain(|recent| recent != key);
                tabs.recent.insert(0, key.clone());
            }
        }
        tabs.recent
            .retain(|key| tabs.tabs.iter().any(|tab| &tab.key == key));
        let actual = selected.as_deref().map_or(UiValue::Null, UiValue::from);
        let fallback = control.initialized
            && matches!(control.port, ValuePort::Local(_))
            && control.accepted != actual;
        let revision = control.revision.wrapping_add(1);
        let indicator = control.part(INDICATOR).is_some();
        if fallback {
            self.publish_value(id, actual, revision, ChangeSource::Programmatic);
        }
        if indicator {
            self.indicators.insert(id);
        } else {
            self.indicators.remove(&id);
            self.timed.remove(&id);
        }
        self.tabs_lifecycle.insert(id);
    }

    pub(super) fn sync_tabs_mount(
        &mut self,
        mount: &mut MountedBlueprint,
        store: &mut DataStore,
    ) -> bool {
        let mut changed = false;
        let mut pending = std::mem::take(&mut self.tabs_lifecycle);
        pending.retain(|&id| {
            let Some(control) = self.controls.get(id) else {
                return false;
            };
            let Behavior::Tabs(tabs) = &control.behavior else {
                return false;
            };
            if !mount.is_live_node(control.root) {
                return true;
            }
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
        let Some(header) = tabs
            .selected
            .as_deref()
            .and_then(|key| tabs.tabs.iter().find(|tab| tab.key == key))
            .map(|tab| tab.header)
        else {
            return;
        };
        if tabs
            .indicator
            .update(tree, node, header, tabs.orientation)
            .is_some()
        {
            tabs.indicator.apply(tree, node);
        }
        if tabs.indicator.moving() {
            self.timed.insert(id);
            tree.request_anim_frame(node);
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
