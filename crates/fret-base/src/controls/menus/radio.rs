use fret_core::TransactionId;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::runtime) struct RadioGroupId {
    scope: NodeId,
    name: SmolStr,
}

#[derive(Debug, Default)]
pub(in crate::runtime) struct RadioGroup {
    members: SmallVec<[ControlId; 4]>,
    selected_key: Option<ControlId>,
    pub(in crate::runtime) pending: Option<RadioGroupEdit>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct RadioGroupEdit {
    /// The previous selection settles before the new selection.
    pub(in crate::runtime) members: [RadioEdit; 2],
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct RadioEdit {
    pub(in crate::runtime) key: EditKey,
    pub(in crate::runtime) state: RadioEditState,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) enum RadioEditState {
    Pending,
    Applied { revision: u64, readback: bool },
}

impl BaseRuntime {
    pub(in crate::runtime) fn sync_menu_radio(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        activated: bool,
    ) {
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return;
        };
        if menu.popup() {
            let handler = control.part(CONTENT).and_then(|content| {
                store
                    .has_deliverable_event(tree, content, &EventKind::Dismiss)
                    .then(|| tree.authored_handler(content, &EventKind::Dismiss))
                    .flatten()
            });
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.dismiss_handler = handler;
            }
            return;
        }
        if menu.kind != ControlKind::MenuItemRadio {
            return;
        }
        // The skin may give the host ownership of the group's checked values.
        if control.port.mode() == PortMode::Controlled && menu.host_owned_group {
            self.unregister_menu_radio(tree, id);
            let checked = self.controls[id].accepted == UiValue::Bool(true);
            self.project_menu_radio(tree, id, checked);
            return;
        }
        let checked = control.accepted == UiValue::Bool(true);
        let group = RadioGroupId {
            scope: self
                .enclosing_menu(tree, control.root)
                .map(|owner| self.controls[owner].root)
                .or_else(|| tree.parent(control.root))
                .unwrap_or(control.root),
            name: menu.group.clone(),
        };
        let joined = menu.radio_group.as_ref() != Some(&group);
        if joined {
            self.unregister_menu_radio(tree, id);
            self.menu_radio_groups
                .entry(group.clone())
                .or_default()
                .members
                .push(id);
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        menu.radio_group = Some(group.clone());
        let previously_checked = std::mem::replace(&mut menu.radio_checked, checked);
        let newly_checked = checked && !previously_checked;
        let group = self
            .menu_radio_groups
            .get_mut(&group)
            .expect("registered radio group");
        let previous = group.selected_key;
        if checked && (activated || !joined && newly_checked || previous.is_none()) {
            group.selected_key = Some(id);
        } else if !checked && previous == Some(id) {
            group.selected_key = group
                .members
                .iter()
                .copied()
                .find(|&member| self.controls[member].accepted == UiValue::Bool(true));
        }
        let selected = group.selected_key;
        if previous != selected {
            if let Some(previous) = previous {
                self.project_menu_radio(tree, previous, false);
            }
            if let Some(selected) = selected {
                self.project_menu_radio(tree, selected, true);
            }
        }
    }

    fn project_menu_radio(&mut self, tree: &mut UiTree, id: ControlId, selected: bool) {
        let control = &mut self.controls[id];
        if let Behavior::Menus(menu) = &mut control.behavior {
            menu.radio_selected = selected;
            if let Some(projector) = &self.projector {
                control.behavior.project(projector, tree, control);
            }
        }
    }

    pub(super) fn select_menu_radio(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        selection: Option<MenuSelection>,
    ) -> Option<EditKey> {
        self.retire_stale_menu_radio_group(tree, id);
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return None;
        };
        let group = self.menu_radio_groups.get(menu.radio_group.as_ref()?)?;
        if group.pending.is_some()
            || group
                .members
                .iter()
                .any(|&member| self.controls[member].waiting_for_receipt())
        {
            return None;
        }
        let loser = group.selected_key.filter(|&loser| loser != id);
        if loser.is_some_and(|loser| {
            let control = &self.controls[loser];
            !control.writable() || control.port.is_secret(store)
        }) {
            return None;
        }
        let reason = ChangeReason::TriggerToggle;
        let winner = self.prepare_menu_radio_edit(tree, id, origin, true, None)?;
        if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
            menu.selected_close = selection.map(|selection| (winner, true, selection));
        }
        let submitted = if let Some(loser) = loser {
            let origin = EditOrigin {
                target: self.controls[loser].root,
                ..origin
            };
            if let Some(loser_key) = self.prepare_menu_radio_edit(
                tree,
                loser,
                origin,
                false,
                Some(TransactionId(winner.tx)),
            ) {
                let submitted = self.submit_menu_radio_group(tree, store, winner, loser_key);
                if submitted.is_none() && self.controls[loser].edit_key() == Some(loser_key) {
                    self.cancel_edit(tree, loser, false, reason);
                }
                submitted
            } else {
                None
            }
        } else {
            self.submit(tree, store, id)
        };
        if submitted.is_none() && self.controls[id].edit_key() == Some(winner) {
            self.cancel_edit(tree, id, false, reason);
        }
        submitted
    }

    fn prepare_menu_radio_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        checked: bool,
        tx: Option<TransactionId>,
    ) -> Option<EditKey> {
        if self.controls[id].draft.is_some() {
            self.cancel(tree, id, false);
        }
        let reason = ChangeReason::TriggerToggle;
        self.begin_edit_in(tree, id, origin, reason, tx)?;
        let key = self.preview_edit(
            tree,
            id,
            EditProposal::absolute(UiValue::Bool(checked), EditPhase::Commit, reason),
        );
        if key.is_none() {
            self.cancel_edit(tree, id, false, reason);
        }
        key
    }

    pub(in crate::runtime) fn menu_radio_group_mut(
        &mut self,
        id: ControlId,
    ) -> Option<&mut RadioGroup> {
        let Behavior::Menus(menu) = &self.controls.get(id)?.behavior else {
            return None;
        };
        self.menu_radio_groups.get_mut(menu.radio_group.as_ref()?)
    }

    pub(in crate::runtime) fn has_pending_menu_radio_edit(&self, key: EditKey) -> bool {
        let Some(Behavior::Menus(menu)) =
            self.controls.get(key.control).map(|state| &state.behavior)
        else {
            return false;
        };
        menu.radio_group
            .as_ref()
            .and_then(|id| self.menu_radio_groups.get(id)?.pending.as_ref())
            .is_some_and(|group| group.members.iter().any(|member| member.key == key))
    }

    pub(in crate::runtime) fn take_radio_group_edit(
        &mut self,
        key: EditKey,
    ) -> Option<RadioGroupEdit> {
        self.menu_radio_group_mut(key.control)?
            .pending
            .take_if(|group| group.members.iter().any(|member| member.key == key))
    }

    pub(super) fn retire_stale_menu_radio_group(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(group) = self
            .menu_radio_group_mut(id)
            .and_then(|group| group.pending)
        else {
            return;
        };
        if group.members.iter().any(|member| {
            self.controls.get(member.key.control).is_none_or(|control| {
                !control.draft.as_ref().is_some_and(|draft| {
                    draft.key == member.key && draft.matches_nodes(tree, control.root)
                })
            })
        }) && let Some(retired) = self.take_radio_group_edit(group.members[0].key)
        {
            self.cancel_radio_group_edit(tree, retired);
        }
    }

    pub(in crate::runtime) fn cancel_radio_group_edit(
        &mut self,
        tree: &mut UiTree,
        group: RadioGroupEdit,
    ) {
        for member in group.members {
            if self
                .controls
                .get(member.key.control)
                .and_then(ControlState::edit_key)
                == Some(member.key)
            {
                self.cancel_edit(tree, member.key.control, false, ChangeReason::TriggerToggle);
                self.project(tree, member.key.control);
            }
        }
    }

    pub(super) fn unregister_menu_radio(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(group) = self.menu_radio_group_mut(id).and_then(|group| {
            group.pending.take_if(|pending| {
                pending
                    .members
                    .iter()
                    .any(|member| member.key.control == id)
            })
        }) {
            self.cancel_radio_group_edit(tree, group);
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if let Some(group_id) = menu.radio_group.take() {
            let group = self
                .menu_radio_groups
                .get_mut(&group_id)
                .expect("registered radio group");
            group.members.retain(|member| *member != id);
            let replacement = if group.selected_key == Some(id) {
                menu.radio_selected = false;
                group.selected_key = group
                    .members
                    .iter()
                    .copied()
                    .find(|&member| self.controls[member].accepted == UiValue::Bool(true));
                group.selected_key
            } else {
                None
            };
            if group.members.is_empty() {
                self.menu_radio_groups.remove(&group_id);
            }
            if let Some(replacement) = replacement {
                self.project_menu_radio(tree, replacement, true);
            }
        }
    }
}
