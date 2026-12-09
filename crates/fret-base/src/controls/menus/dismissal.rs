use crate::{
    DismissAttempt,
    runtime::layers::{DismissIntent, can_delegate_dismiss},
};

use super::*;

impl BaseRuntime {
    pub(super) fn close_menu_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        selection: Option<MenuSelection>,
    ) -> Option<EditKey> {
        let selection = selection?;
        if !matches!(&self.controls.get(selection.id)?.behavior, Behavior::Menus(menu) if menu.presentation == selection.presentation)
        {
            return None;
        }
        self.close_menu_chain(
            tree,
            store,
            Some(selection.id),
            selection.surface,
            selection.seat,
            selection.source,
        )
    }

    pub(super) fn close_menu_chain(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        popup: Option<ControlId>,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let id = self.top_menu(tree, popup?)?;
        self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface,
                seat,
                source,
                reason: ChangeReason::Programmatic,
                ..MenuClose::default()
            },
        )
        .edit()
    }

    pub(super) fn top_menu(&self, tree: &UiTree, id: ControlId) -> Option<ControlId> {
        self.open_menu_content(tree, id)?;
        std::iter::successors(Some(id), |&id| {
            let parent = self.enclosing_menu(tree, self.controls[id].root)?;
            self.open_menu_content(tree, parent).map(|_| parent)
        })
        .last()
    }

    pub(super) fn close_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        mut close: MenuClose,
    ) -> MenuCloseResult {
        let Some(branch_root) = self.open_menu_content(tree, id) else {
            return MenuCloseResult::Ignored;
        };
        let origin = EditOrigin {
            target: branch_root,
            surface: close.surface,
            seat: close.seat,
            source: close.source,
        };
        let Some(intent) = close
            .dismiss
            .or_else(|| DismissIntent::new(tree, origin, close.reason))
        else {
            return MenuCloseResult::Ignored;
        };
        close.dismiss = Some(intent);
        close.focus_intent_revision = tree.focus_intent_revision_for_seat(close.seat);
        let mut branch = SmallVec::<[NodeId; 4]>::from_slice(&[branch_root]);
        for layer in tree.surface_layers(close.surface) {
            if layer.kind == LayerKind::Menu
                && layer
                    .parent_layer
                    .is_some_and(|parent| branch.contains(&parent))
                && tree.eligibility(layer.root).is_focus_eligible()
            {
                branch.push(layer.root);
            }
        }
        for root in branch.into_iter().rev() {
            let Some(owner) = self.part_owner(root) else {
                return MenuCloseResult::Ignored;
            };
            let id = owner.control;
            let Some(step) = self.menu_layer(tree, id) else {
                return MenuCloseResult::Ignored;
            };
            let Behavior::Menus(menu) = &self.controls[id].behavior else {
                unreachable!()
            };
            if menu.closing {
                self.retarget_pending_submenu_close(branch_root, &mut close);
                intent.reject(tree);
                return MenuCloseResult::Handled;
            }
            close.steps.push(MenuLayer {
                parent: self
                    .menu_parent_generation(tree, id)
                    .map(|parent| (parent.id, parent.presentation)),
                ..step
            });
        }
        let mut outermost = None;
        for (index, &step) in close.steps.iter().enumerate() {
            if !can_delegate_dismiss(&self.controls[step.id], store, tree, step.root) {
                continue;
            }
            let origin = EditOrigin {
                target: step.root,
                ..origin
            };
            let Some(delegate) = DismissIntent::new(tree, origin, close.reason) else {
                intent.reject(tree);
                return MenuCloseResult::Handled;
            };
            if !delegate.delegate(tree, store) {
                intent.reject(tree);
                return MenuCloseResult::Handled;
            }
            close.delegated.push((step, delegate));
            outermost = Some((index, step.id));
        }
        if let Some((index, id)) = outermost
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
        {
            // Acceptance also retires descendants, so only the ancestors can need a new edit.
            intent.reject(tree);
            close.dismiss = None;
            close.steps.drain(..=index);
            menu.delegated_close = Some(Box::new(close));
            return MenuCloseResult::Handled;
        }
        self.start_menu_close(tree, store, close)
            .map_or(MenuCloseResult::Handled, MenuCloseResult::Edited)
    }

    fn retarget_pending_submenu_close(&mut self, root: NodeId, close: &mut MenuClose) {
        let Some(MenuAfter::Switch {
            target: Some(target),
            contact: Some(contact),
        }) = &close.after
        else {
            return;
        };
        if !matches!(target.scope, MenuSwitchScope::Branch(_)) {
            return;
        }
        for id in self.active_edits.iter().copied() {
            let control = &mut self.controls[id];
            if control.waiting_for_receipt()
                && let Some(edit) = control.edit_key()
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((key, pending)) = &mut menu.completion
                && *key == edit
                && pending.steps.last().is_some_and(|step| step.root == root)
                && (pending.surface, pending.seat) == (close.surface, close.seat)
                && match &pending.after {
                    Some(MenuAfter::Switch {
                        contact: pending, ..
                    }) => *pending == Some(*contact),
                    Some(MenuAfter::FocusHovered(hover)) => hover.contact == *contact,
                    None => pending.reason == ChangeReason::Blur,
                    _ => false,
                }
            {
                pending.after = close.after.take();
                pending.focus_intent_revision = close.focus_intent_revision;
                return;
            }
        }
    }

    fn start_menu_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        close: MenuClose,
    ) -> Option<EditKey> {
        for step in &close.steps {
            if !close.delegated.is_empty() && self.closed_menu_presentation(tree, *step) {
                continue;
            }
            if let Behavior::Menus(menu) = &mut self.controls[step.id].behavior {
                menu.closing = true;
                menu.hover = None;
                menu.hover_leave = None;
                menu.corridor_hovers.clear();
                menu.context_hold = None;
                self.timed.remove(&step.id);
            }
        }
        self.continue_menu_close(tree, store, close)
    }

    pub(in crate::runtime) fn resume_delegated_menu_closes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        for MenuSwitch(mut close) in std::mem::take(&mut self.delegated_menu_closes) {
            if tree.focus_intent_revision_for_seat(close.seat) != close.focus_intent_revision
                || !self.delegated_menu_accepted(tree, &close)
                || close.steps.iter().any(|&step| {
                    !self.closed_menu_presentation(tree, step)
                        && (!self.same_menu_presentation(tree, close.surface, step)
                            || matches!(&self.controls[step.id].behavior, Behavior::Menus(menu) if menu.closing))
                })
            {
                continue;
            }
            if let Some(MenuAfter::Tab(tab)) = &mut close.after {
                tab.focus_revision = tree.focus_revision_for_seat(close.seat);
            }
            self.start_menu_close(tree, store, close);
        }
    }

    fn same_menu_presentation(&self, tree: &UiTree, surface: NodeId, step: MenuLayer) -> bool {
        self.controls.get(step.id).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.presentation == step.presentation && menu.layer == Some(step.root))
                && self
                    .menu_parent_generation(tree, step.id)
                    .map(|parent| (parent.id, parent.presentation))
                    == step.parent
                && tree.layer_surface(step.root) == Some(surface)
                && tree.layer_open_generation(step.root) == Some(step.generation)
        })
    }

    fn closed_menu_presentation(&self, tree: &UiTree, step: MenuLayer) -> bool {
        self.controls.get(step.id).is_some_and(|control| {
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.presentation == step.presentation.wrapping_add(1)
                    && menu.layer == Some(step.root)
                    && !menu.open.requested_open)
                && control.part(CONTENT) == Some(step.root)
                && control.accepted == UiValue::Bool(false)
                && tree.kind(step.root).is_some()
                && self
                    .enclosing_menu(tree, control.root)
                    .filter(|&id| self.controls[id].spec.kind != ControlKind::MenuBar)
                    == step.parent.map(|(id, _)| id)
                && (tree.layer_surface(step.root).is_none()
                    || tree.pseudo_state(step.root).contains(P::EXITING))
        })
    }

    fn delegated_menu_accepted(&self, tree: &UiTree, close: &MenuClose) -> bool {
        // An ancestor can retire the child before its open binding is reconciled.
        // Require the authored close even if retirement already set the accepted value.
        close.delegated.iter().all(|&(step, intent)| {
            intent.occupants_live(tree)
                && self.closed_menu_presentation(tree, step)
                && self.controls[step.id].observed == UiValue::Bool(false)
        })
    }

    fn continue_menu_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mut close: MenuClose,
    ) -> Option<EditKey> {
        if !self.delegated_menu_accepted(tree, &close) {
            close.after = None;
            self.abort_menu_close(tree, close);
            return None;
        }
        if close.dismiss.is_some_and(|intent| !intent.is_current(tree))
            || close.steps.iter().any(|&step| {
                !self.same_menu_presentation(tree, close.surface, step)
                    && !(!close.delegated.is_empty() && self.closed_menu_presentation(tree, step))
            })
        {
            self.abort_menu_close(tree, close);
            return None;
        }
        let Some(step) = close.steps.get(close.settled).copied() else {
            if !matches!(close.after, Some(MenuAfter::Tab(_)))
                && tree.focus_intent_revision_for_seat(close.seat) != close.focus_intent_revision
            {
                close.after = None;
            }
            let focus_revision = tree.focus_revision_for_seat(close.seat);
            let mut handoff = None;
            let instant = if let Some(MenuAfter::Switch {
                target: Some(target),
                contact,
            }) = &close.after
            {
                if let (
                    MenuSwitchScope::Bar(bar),
                    Some(contact @ (device, pointer)),
                    Some(previous),
                ) = (target.scope, *contact, close.steps.last())
                {
                    let gesture = (close.surface, contact);
                    if self.menu_bar_presses.get(&gesture).is_some_and(|press| {
                        press.bar == Some(bar)
                            && press.menu == previous.id
                            && press.armed
                            && tree
                                .pointer_capture_for_device(device, pointer)
                                .is_some_and(|capture| capture.target == press.capture)
                    }) {
                        handoff = self
                            .menu_bar_presses
                            .remove(&gesture)
                            .map(|press| (contact, press));
                    }
                }
                true
            } else {
                false
            };
            for step in &close.steps {
                if !close.delegated.is_empty() && self.closed_menu_presentation(tree, *step) {
                    continue;
                }
                let control = &mut self.controls[step.id];
                let can_close = control.writable() && !control.port.is_secret(store);
                if let Behavior::Menus(menu) = &mut control.behavior {
                    menu.closing = false;
                    menu.detached |= !can_close;
                }
                if close.reason == ChangeReason::Escape {
                    tree.prefer_layer_invoker_focus_on_close(step.root);
                }
            }
            if let Some(attempt) = close.dismiss.and_then(|intent| intent.attempt) {
                let _ = tree.resolve_managed_dismiss_attempt(attempt, true);
            }
            for step in close.steps {
                if !close.delegated.is_empty() && self.closed_menu_presentation(tree, step) {
                    continue;
                }
                if instant {
                    let _ = tree.close_layer(step.root);
                    // This is an accepted controller close, not external anchor detachment.
                    self.anchored_overlays.remove(&step.id);
                }
                self.project(tree, step.id);
            }
            match close.after {
                Some(MenuAfter::Switch {
                    target: Some(target),
                    ..
                }) => {
                    if let Some((contact @ (device, pointer), mut press)) = handoff
                        && tree.semantics_id(target.trigger) == target.trigger_identity
                        && let Some(owner) = self.part_owner(target.trigger)
                        && self.menu_trigger_enabled(tree, owner.control, target.trigger)
                        && tree.capture_pointer_for_device(
                            device,
                            PointerCapture {
                                id: pointer,
                                target: target.trigger,
                                button: PointerButton::Primary,
                                pointer_lock: false,
                                cancel_on_escape: true,
                            },
                        )
                    {
                        press.menu = owner.control;
                        press.trigger = target.trigger;
                        press.identity = target.trigger_identity;
                        press.capture = target.trigger;
                        press.panel = None;
                        self.menu_bar_presses
                            .insert((close.surface, contact), press);
                    }
                    self.perform_menu_switch(tree, store, target, true);
                }
                Some(MenuAfter::FocusHovered(hover)) if self.valid_menu_hover(tree, hover) => {
                    let _ = tree.set_focus_for_seat(close.surface, close.seat, hover.target);
                }
                Some(MenuAfter::Reposition {
                    menu,
                    opening,
                    identity,
                }) => {
                    if tree.semantics_id(opening.target) == identity {
                        self.reposition_context_menu(tree, menu, opening);
                    }
                }
                Some(MenuAfter::Context {
                    menu,
                    target,
                    identity,
                    point,
                }) if tree.semantics_id(target) == identity
                    && self.context_menu_at(tree, target) == Some(menu)
                    && visible_menu_bounds(tree, close.surface, target)
                        .is_some_and(|bounds| bounds.contains(point[0], point[1])) =>
                {
                    self.invoke_context_menu(
                        tree,
                        store,
                        close.surface,
                        close.seat,
                        close.source,
                        target,
                        Some(point),
                    );
                }
                Some(MenuAfter::Tab(tab)) => {
                    self.continue_menu_tab(tree, close.surface, close.seat, tab, focus_revision)
                }
                _ => {}
            }
            return None;
        };
        let control = &self.controls[step.id];
        if control.accepted == UiValue::Bool(false)
            || !control.writable()
            || control.port.is_secret(store)
        {
            close.settled += 1;
            return self.continue_menu_close(tree, store, close);
        }
        self.write_menu(
            tree,
            store,
            step.id,
            MenuIntent {
                surface: close.surface,
                target: step.root,
                seat: close.seat,
                source: close.source,
                point: None,
                open: false,
                completion: Some(close),
                hover: None,
                focus: MenuInitialFocus::None,
                instant: false,
            },
        )
    }

    pub(super) fn abort_menu_close(&mut self, tree: &mut UiTree, close: MenuClose) {
        if let Some(intent) = close.dismiss {
            intent.reject(tree);
        }
        let detached_tab = match close.after {
            Some(MenuAfter::Tab(tab))
                if close
                    .steps
                    .last()
                    .is_some_and(|step| tree.layer_surface(step.root).is_none())
                    && tab.live_trigger(tree).is_none() =>
            {
                Some(tab)
            }
            _ => None,
        };
        for step in close.steps {
            if let Some(control) = self.controls.get_mut(step.id)
                && let Behavior::Menus(menu) = &mut control.behavior
                && menu.presentation == step.presentation
            {
                menu.closing = false;
                self.project(tree, step.id);
            }
        }
        if let Some(tab) = detached_tab {
            self.continue_menu_tab(
                tree,
                close.surface,
                close.seat,
                tab,
                tree.focus_revision_for_seat(close.seat),
            );
        }
    }

    fn continue_menu_tab(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        tab: MenuTab,
        revision: u64,
    ) {
        let trigger = tab.live_trigger(tree);
        if !tree.window_has_focus(surface)
            || revision != tab.focus_revision
                && (trigger.is_some()
                    || tree.focus_intent_revision_for_seat(seat) != tab.intent_revision)
        {
            return;
        }
        self.settle_logical_focus(tree);
        let anchor = trigger.or_else(|| {
            tab.bar
                .and_then(|bar| self.controls.get(bar).map(|control| control.root))
        });
        if let Some(anchor) = anchor {
            let _ = tree.tab_focus_from(surface, anchor, tab.backwards);
        } else {
            let _ = tree.tab_focus(surface, tab.backwards);
        }
    }

    pub(in crate::runtime) fn dismiss_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        attempt: DismissAttempt,
    ) -> bool {
        if !matches!(&self.controls[id].behavior, Behavior::Menus(menu) if menu.popup())
            || self.controls[id].part(CONTENT) != Some(attempt.root)
        {
            return false;
        }
        use fret_core::behaviors::DismissReason;
        let id = match attempt.reason {
            DismissReason::Backdrop
            | DismissReason::PointerDownOutside
            | DismissReason::Blur
            | DismissReason::FocusOutside => self.top_menu(tree, id).unwrap_or(id),
            DismissReason::Escape | DismissReason::Wheel => id,
        };
        let Some(intent) = DismissIntent::from_attempt(tree, attempt) else {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
            return false;
        };
        let result = self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface: attempt.surface,
                seat: attempt.seat,
                source: attempt.source,
                reason: intent.reason,
                dismiss: Some(intent),
                ..MenuClose::default()
            },
        );
        if !result.handled() {
            intent.reject(tree);
        }
        true
    }

    pub(in crate::runtime) fn finish_menu_write(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        closed: bool,
    ) -> Option<MenuSwitch> {
        if let Some(group) = self.take_radio_group_edit(key) {
            self.cancel_radio_group_edit(tree, group);
        }
        let Behavior::Menus(menu) = &mut self.controls.get_mut(key.control)?.behavior else {
            return None;
        };
        menu.selected_close
            .take_if(|(pending, _, _)| *pending == key);
        if menu
            .pending_open
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            menu.pending_open = None;
            menu.opening = None;
        }
        if menu
            .completion
            .as_ref()
            .is_none_or(|(pending, _)| *pending != key)
        {
            return None;
        }
        let mut close = menu.completion.take()?.1;
        if closed {
            close.settled += 1;
            Some(MenuSwitch(close))
        } else {
            self.abort_menu_close(tree, close);
            None
        }
    }

    pub(in crate::runtime) fn finish_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        switch: MenuSwitch,
        _open: bool,
    ) {
        self.continue_menu_close(tree, store, switch.0);
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuSelection {
    pub(super) id: ControlId,
    pub(super) presentation: u64,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    pub(super) source: ChangeSource,
}

#[derive(Debug, Default)]
pub(super) struct MenuClose {
    pub(super) steps: SmallVec<[MenuLayer; 4]>,
    pub(super) settled: usize,
    pub(super) delegated: SmallVec<[(MenuLayer, DismissIntent); 1]>,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    pub(super) source: ChangeSource,
    pub(super) reason: ChangeReason,
    pub(super) dismiss: Option<DismissIntent>,
    pub(super) focus_intent_revision: u64,
    pub(super) after: Option<MenuAfter>,
}

pub(super) enum MenuCloseResult {
    Ignored,
    Handled,
    Edited(EditKey),
}

impl MenuCloseResult {
    pub(super) fn handled(&self) -> bool {
        !matches!(self, Self::Ignored)
    }

    pub(super) fn edit(self) -> Option<EditKey> {
        match self {
            Self::Edited(key) => Some(key),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuTab {
    pub(super) trigger: Option<(NodeId, u64)>,
    pub(super) bar: Option<ControlId>,
    pub(super) backwards: bool,
    pub(super) focus_revision: u64,
    pub(super) intent_revision: u64,
}

impl MenuTab {
    fn live_trigger(self, tree: &UiTree) -> Option<NodeId> {
        let (node, identity) = self.trigger?;
        (tree.kind(node).is_some()
            && tree.semantics_id(node) == identity
            && !tree
                .semantic_flags(node)
                .intersects(F::DISABLED | F::HIDDEN))
        .then_some(node)
    }
}

#[derive(Debug)]
pub(super) enum MenuAfter {
    FocusHovered(MenuHover),
    Switch {
        target: Option<MenuTarget>,
        contact: Option<PointerContact>,
    },
    Tab(MenuTab),
    Reposition {
        menu: ControlId,
        opening: MenuOpening,
        identity: u64,
    },
    Context {
        menu: ControlId,
        target: NodeId,
        identity: u64,
        point: [f32; 2],
    },
}

#[derive(Debug)]
pub(in crate::runtime) struct MenuSwitch(pub(super) MenuClose);
