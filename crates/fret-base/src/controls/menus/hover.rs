use fret_core::{OccupantId, SeatStamp, WakeReason, input::InputDeviceId};

use crate::hover::HoverEntry;

use super::*;

const SUBMENU_DELAY: Duration = Duration::from_millis(160);

impl BaseRuntime {
    pub(in crate::runtime) fn hover_switch_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        device: InputDeviceId,
        filter: Option<&HitFilter<'_>>,
    ) {
        let contact = event.pointer_id().map(|id| (device, id));
        let seat = tree.seat_for_input(event, device);
        if let InputEvent::PointerMove { point, .. } = *event
            && let Some(contact) = contact
            && let Some(press) = self.menu_bar_presses.get_mut(&(surface, contact))
            && press.holds_capture(tree)
        {
            press.armed |= press.moved(point);
        }
        if matches!(
            event,
            InputEvent::Wheel { .. } | InputEvent::TrackpadScroll { .. }
        ) && self
            .menu_pointer_focus
            .0
            .iter()
            .any(|focus| focus.on(surface, seat))
        {
            if filter.is_some() {
                tree.reconcile_pointer_hover_with_hit_filter(surface, filter);
            }
            self.reconcile_menu_pointer_focus_entries(tree, Some((surface, seat)));
        }
        if matches!(
            event,
            InputEvent::KeyDown { .. } | InputEvent::Navigate { .. } | InputEvent::TextCommit(_)
        ) {
            self.menu_pointer_focus
                .0
                .retain(|focus| !focus.on(surface, seat));
        } else if matches!(event, InputEvent::WindowFocus(false)) {
            self.menu_pointer_focus
                .0
                .retain(|focus| focus.surface != surface);
        }
        let invalid: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                let Behavior::Menus(menu) = &self.controls[id].behavior else {
                    return false;
                };
                let Some(pending) = menu.pending_open.get() else {
                    return false;
                };
                if !pending.is_live(tree) {
                    return true;
                }
                let Some(hover) = pending.payload.hover else {
                    return false;
                };
                if hover.surface != surface {
                    return contact == Some(hover.contact)
                        && matches!(event, InputEvent::PointerMove { .. });
                }
                match *event {
                    InputEvent::WindowFocus(false) => true,
                    InputEvent::PointerLeave { .. }
                    | InputEvent::PointerCancel { .. }
                    | InputEvent::PointerDown { .. } => contact == Some(hover.contact),
                    InputEvent::PointerMove { .. } if contact == Some(hover.contact) => {
                        !self.valid_menu_hover(tree, hover)
                            || hover.parent.is_none()
                                && tree
                                    .pointer_hit_in_for_device(surface, device, hover.contact.1)
                                    .and_then(|hit| self.target(tree, hit))
                                    != Some((id, hover.target))
                    }
                    _ => false,
                }
            })
            .collect();
        for id in invalid {
            self.cancel(tree, id, true);
            self.project(tree, id);
        }
        let motion = match *event {
            InputEvent::PointerMove { id, point, .. }
                if tree.pointer_hover_eligible_for_device(device, id)
                    && (tree.pointer_capture_for_device(device, id).is_none()
                        || self.menu_bar_press(tree, surface, (device, id)).is_some()) =>
            {
                Some((id, point))
            }
            _ => None,
        };
        if matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::WindowFocus(false)
        ) {
            self.sync_menu_branch_hovers(tree, surface);
        }
        if let Some((id, point)) = motion {
            let hit = if tree.pointer_capture_for_device(device, id).is_none() {
                tree.pointer_hit_in_for_device(surface, device, id)
            } else {
                tree.hit_test_with(surface, point, filter)
            };
            self.update_menu_hover(tree, surface, (device, id), hit);
        } else if matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerDown { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::WindowFocus(false)
        ) {
            self.cancel_menu_hover(tree, surface, contact, None);
            if matches!(
                event,
                InputEvent::PointerLeave { .. } | InputEvent::PointerCancel { .. }
            ) && let Some(contact) = contact
            {
                self.update_menu_hover(tree, surface, contact, None);
            }
        }
        if !matches!(
            event,
            InputEvent::PointerMove { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::WindowFocus(false)
        ) {
            return;
        }
        self.track_menu_corridor_hover(
            tree,
            surface,
            contact,
            motion.map(|(_, point)| point),
            filter,
        );
        let hovered = motion.and_then(|(id, point)| {
            self.hovered_menu_switch(
                tree,
                surface,
                tree.pointer_device_seat(device),
                (device, id),
                point,
                filter,
            )
        });
        self.apply_hovered_menu_switch(tree, store, surface, contact, hovered, motion.is_some());
    }

    fn apply_hovered_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        contact: Option<PointerContact>,
        mut hovered: Option<(ControlId, MenuTarget)>,
        moving: bool,
    ) {
        for id in self.active_edits.iter().copied() {
            let control = &mut self.controls[id];
            if control.waiting_for_receipt()
                && let Some(pending_key) = control
                    .draft
                    .as_ref()
                    .filter(|draft| draft.surface.root == surface)
                    .map(|draft| draft.key)
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((
                    key,
                    MenuClose {
                        after:
                            Some(MenuAfter::Switch {
                                target,
                                contact: Some(pending_contact),
                            }),
                        steps,
                        ..
                    },
                )) = &mut menu.completion
                && *key == pending_key
                && contact.is_none_or(|contact| *pending_contact == contact)
            {
                // Keep the close transaction and replace its continuation with the current hit.
                *target = if hovered.as_ref().is_some_and(|(previous, _)| {
                    steps.last().is_some_and(|step| *previous == step.id)
                }) {
                    hovered.take().map(|(_, switch)| switch)
                } else if target
                    .as_ref()
                    .and_then(|target| target.hover)
                    .is_some_and(|hover| {
                        let (device, pointer) = hover.contact;
                        moving
                            && contact == Some(hover.contact)
                            && tree.pointer_hovers_for_device(device, pointer, hover.target)
                            && tree.pointer_capture_for_device(device, pointer).is_none()
                    })
                {
                    target.take()
                } else {
                    None
                };
            }
        }
        if let Some((previous, switch)) = hovered {
            self.close_for_menu_switch(tree, store, previous, switch, contact);
        }
    }

    fn track_menu_corridor_hover(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        contact: Option<PointerContact>,
        point: Option<[f32; 2]>,
        filter: Option<&HitFilter<'_>>,
    ) {
        for layer in tree.surface_layers(surface).filter(|layer| {
            layer.kind == LayerKind::Menu && layer.parent_layer.is_none() && layer.safe_corridor
        }) {
            let Some(owner) = self.part_owner(layer.root) else {
                continue;
            };
            let id = owner.control;
            let sample = (|| {
                let (contact @ (device, pointer), point) = contact.zip(point)?;
                if tree.pointer_capture_for_device(device, pointer).is_some()
                    || tree.pointer_hit_in_for_device(surface, device, pointer)
                        != Some(layer.anchor?)
                {
                    return None;
                }
                let bar = self.enclosing_menu(tree, self.controls[id].root)?;
                let bar = self.controls.get(bar)?;
                if bar.spec.kind != ControlKind::MenuBar {
                    return None;
                }
                // Core still reports the anchor while the corridor is active. Retain the
                // sibling hit admitted by this sample, including its transient hit filter.
                let hit = tree.hit_test_with(bar.root, point, filter)?;
                let (next, trigger) = self.target(tree, hit)?;
                if next == id || self.controls[next].part(TRIGGER) != Some(trigger) {
                    return None;
                }
                Some(MenuCorridorHover {
                    contact,
                    surface,
                    point,
                    bar: bar.root,
                    hit: tree.occupant_id(hit)?,
                    trigger: tree.occupant_id(trigger)?,
                    filtered: filter.is_some(),
                    settled: false,
                })
            })();
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.corridor_hovers.retain(|sample| {
                    sample.surface != surface
                        || contact.is_some_and(|contact| contact != sample.contact)
                });
                menu.corridor_hovers.extend(sample);
            }
        }
    }

    fn cancel_menu_hover(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        contact: Option<PointerContact>,
        retained: Option<(ControlId, NodeId)>,
    ) {
        let cancelled: SmallVec<[_; 4]> = self
            .timed
            .iter()
            .copied()
            .filter(|&id| {
                matches!(&self.controls[id].behavior, Behavior::Menus(menu)
                if menu.hover.is_some_and(|hover| {
                    hover.surface == surface
                        && contact.is_none_or(|contact| contact == hover.contact)
                        && retained != Some((id, hover.target))
                }))
            })
            .collect();
        for id in cancelled {
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.hover = None;
            }
            self.sync_menu_deadline(tree, id);
        }
    }

    pub(in crate::runtime) fn rebase_menu_deadlines(
        &mut self,
        tree: &UiTree,
        previous: Duration,
        now: Duration,
    ) {
        let active: SmallVec<[_; 4]> = self.timed.iter().copied().collect();
        for id in active {
            let Some(control) = self.controls.get_mut(id) else {
                continue;
            };
            let Behavior::Menus(menu) = &mut control.behavior else {
                continue;
            };
            let mut changed = false;
            if let Some(hover) = &mut menu.hover {
                hover.deadline = now.saturating_add(hover.deadline.saturating_sub(previous));
                changed = true;
            }
            if let Some(leave) = &mut menu.hover_leave {
                leave.deadline = now.saturating_add(leave.deadline.saturating_sub(previous));
                changed = true;
            }
            if let Some(hold) = &mut menu.context_hold {
                hold.deadline = now.saturating_add(hold.deadline.saturating_sub(previous));
                changed = true;
            }
            if changed {
                self.sync_menu_deadline(tree, id);
            }
        }
    }

    pub(super) fn sync_menu_deadline(&mut self, tree: &UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return;
        };
        if let Some(deadline) = [
            menu.hover.map(|hover| hover.deadline),
            menu.hover_leave.map(|leave| leave.deadline),
            menu.context_hold.map(|hold| hold.deadline),
        ]
        .into_iter()
        .flatten()
        .chain(
            menu.corridor_hovers
                .iter()
                .any(|hover| hover.settled)
                .then(|| self.timed.now(tree)),
        )
        .min()
        {
            if !self.timed.schedule_deadline(
                tree,
                id,
                control.root,
                WakeReason::Controller,
                deadline,
            ) {
                menu.hover = None;
                menu.hover_leave = None;
                menu.branch_hovers.clear();
                menu.context_hold = None;
                menu.corridor_hovers.clear();
            }
        } else {
            self.timed.remove(&id);
        }
    }

    pub(super) fn current_menu_item(
        &self,
        tree: &UiTree,
        hit: NodeId,
    ) -> Option<(ControlId, NodeId)> {
        let (id, target) = self.target(tree, hit)?;
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let entry = if menu.popup() && control.part(TRIGGER) != Some(target)
            || menu.kind == ControlKind::MenuBar
            || control
                .parts
                .iter()
                .any(|part| part.node == target && matches!(part.owner.part, ITEM | ENTRY))
        {
            id
        } else {
            self.enclosing_menu(tree, control.root)?
        };
        (self.open_menu_content(tree, entry).is_some() && self.menu_items(entry).contains(&target))
            .then_some((entry, target))
    }

    fn update_menu_hover(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        contact: PointerContact,
        hit: Option<NodeId>,
    ) {
        let (device, pointer) = contact;
        let seat = tree.pointer_device_seat(device);
        self.menu_pointer_focus.0.retain(|owner| {
            !(owner.on(surface, seat) && (hit.is_some() || owner.contact == contact))
        });
        let raw_hit = hit;
        let hit = hit.and_then(|hit| self.current_menu_item(tree, hit));
        self.cancel_menu_hover(tree, surface, Some(contact), hit);
        let Some((parent, target)) = hit else {
            return;
        };
        let child = self.open_child_menu(tree, surface, parent);
        let next = self.submenu_hover_target(tree, surface, parent, target);
        if next != child && child.is_some_and(|child| self.submenu_hover_is_held(child)) {
            return;
        }
        let protected = next.is_none()
            && child
                .and_then(|child| self.controls[child].part(TRIGGER))
                .is_some_and(|anchor| {
                    anchor != target && tree.pointer_hovers_for_device(device, pointer, anchor)
                });
        if protected {
            return;
        }
        if (child.is_none() || next.is_some()) && tree.set_focus_for_seat(surface, seat, target) {
            self.menu_pointer_focus.0.push(MenuPointerFocus {
                surface,
                contact,
                seat: tree.seat_stamp(seat),
                hit: raw_hit,
                focus_revision: tree.focus_revision_for_seat(seat),
            });
        }
        if next == child {
            return;
        }
        let Some(parent_layer) = self.menu_layer(tree, parent) else {
            return;
        };
        let control = &mut self.controls[parent];
        let Behavior::Menus(menu) = &mut control.behavior else {
            return;
        };
        if menu.closing || menu.hover.is_some() {
            return;
        }
        menu.hover = Some(MenuHover {
            surface,
            contact,
            target,
            identity: tree.semantics_id(target),
            parent: Some(parent_layer),
            deadline: self.timed.now(tree).saturating_add(SUBMENU_DELAY),
        });
        self.sync_menu_deadline(tree, parent);
    }

    fn sync_menu_branch_hovers(&mut self, tree: &UiTree, surface: NodeId) {
        let panels: SmallVec<[_; 4]> = tree
            .surface_layers(surface)
            .filter(|layer| {
                layer.kind == LayerKind::Menu
                    && layer.parent_layer.is_some()
                    && !tree.pseudo_state(layer.root).contains(P::EXITING)
            })
            .filter_map(|layer| {
                self.part_owner(layer.root)
                    .map(|owner| (owner.control, layer.root))
            })
            .collect();
        for (id, panel) in panels {
            self.sync_submenu_hover(tree, id, surface, panel);
        }
    }

    pub(super) fn sync_submenu_hover(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        surface: NodeId,
        panel: NodeId,
    ) {
        let control = &mut self.controls[id];
        let trigger = control.part(TRIGGER);
        let Behavior::Menus(menu) = &mut control.behavior else {
            return;
        };
        if !menu.opening.as_ref().is_some_and(|opening| opening.hovered) || menu.closing {
            return;
        }
        let focused = tree.window_has_focus(surface);
        // A departing contact can still own the leave after Core drops its position.
        let previous = menu
            .branch_hovers
            .iter()
            .copied()
            .filter(|entry| entry.surface.node == surface && entry.is_eligible_in(tree))
            .last();
        if !focused {
            menu.branch_hovers.clear_surface(surface);
        } else {
            let in_branch = |(device, pointer)| {
                Self::hit_in_hovered_branch(
                    tree,
                    surface,
                    panel,
                    trigger,
                    tree.pointer_hit_in_for_device(surface, device, pointer),
                )
            };
            menu.branch_hovers.retain_live(tree, |entry, _| {
                entry.surface.node == surface && in_branch(entry.contact)
            });
            for contact in tree
                .pointer_contacts_in(surface)
                .filter(|&contact| in_branch(contact))
            {
                if !menu.branch_hovers.contains(contact) {
                    menu.branch_hovers.insert(tree, surface, contact, ());
                }
            }
        }
        if menu.branch_hovers.is_hovered() || !focused {
            if menu.hover_leave.take().is_some() {
                self.sync_menu_deadline(tree, id);
            }
        } else if let Some(hover) = previous
            && menu.hover_leave.is_none()
        {
            menu.hover_leave = Some(MenuLeave {
                hover,
                presentation: menu.presentation,
                deadline: self.timed.now(tree).saturating_add(SUBMENU_DELAY),
            });
            self.sync_menu_deadline(tree, id);
        }
    }

    fn submenu_hover_is_held(&self, id: ControlId) -> bool {
        matches!(&self.controls[id].behavior, Behavior::Menus(menu) if menu.branch_hovers.is_hovered())
    }

    fn hit_in_hovered_branch(
        tree: &UiTree,
        surface: NodeId,
        panel: NodeId,
        trigger: Option<NodeId>,
        hit: Option<NodeId>,
    ) -> bool {
        hit.is_some_and(|hit| {
            let within = |ancestor| {
                std::iter::successors(Some(hit), |&node| tree.parent(node))
                    .any(|node| node == ancestor)
            };
            if within(panel) || trigger.is_some_and(within) {
                return true;
            }
            let mut root = tree
                .surface_layers(surface)
                .rfind(|layer| within(layer.root));
            while let Some(layer) = root {
                if layer.root == panel {
                    return true;
                }
                root = layer.parent_layer.and_then(|parent| {
                    tree.surface_layers(surface)
                        .find(|layer| layer.root == parent)
                });
            }
            false
        })
    }

    pub(super) fn submenu_hover_target(
        &self,
        tree: &UiTree,
        surface: NodeId,
        parent: ControlId,
        target: NodeId,
    ) -> Option<ControlId> {
        let panel = self.open_menu_content(tree, parent)?;
        let owner = self.part_owner(target)?;
        (owner.part == TRIGGER
            && self.controls[owner.control].spec.kind == ControlKind::Menu
            && self.enclosing_menu(tree, self.controls[owner.control].root) == Some(parent)
            && tree.layer_surface(panel) == Some(surface)
            && menu_scope_eligible(tree, target, panel)
            && !tree
                .semantic_flags(target)
                .contains(fret_core::semantics::SemanticsFlags::DISABLED))
        .then_some(owner.control)
    }

    pub(super) fn valid_menu_hover(&self, tree: &UiTree, hover: MenuHover) -> bool {
        let (device, pointer) = hover.contact;
        tree.semantics_id(hover.target) == hover.identity
            && tree.window_has_focus(hover.surface)
            && tree.pointer_hover_eligible_for_device(device, pointer)
            && tree.pointer_capture_for_device(device, pointer).is_none()
            && hover.parent.map_or_else(
                || {
                    tree.can_interact_for_seat(
                        hover.surface,
                        tree.pointer_device_seat(device),
                        hover.target,
                        Interaction::Activate,
                    )
                },
                |parent| {
                    self.valid_menu_parent(tree, hover.surface, parent)
                        && tree
                            .pointer_hit_in_for_device(hover.surface, device, pointer)
                            .and_then(|hit| self.current_menu_item(tree, hit))
                            == Some((parent.id, hover.target))
                },
            )
    }

    pub(in crate::runtime) fn reconcile_menu_pointer_focus(&mut self, tree: &mut UiTree) {
        self.reconcile_popup_presses(tree);
        self.reconcile_pending_menu_opens(tree);
        self.sync_open_submenus(tree);
        self.reconcile_menu_pointer_focus_entries(tree, None);
    }

    fn reconcile_popup_presses(&mut self, tree: &mut UiTree) {
        self.reconcile_menu_bar_presses(tree);
        self.reconcile_select_presses(tree);
    }

    fn reconcile_pending_menu_opens(&mut self, tree: &mut UiTree) {
        let stale: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                matches!(&self.controls[id].behavior, Behavior::Menus(menu)
                if menu.pending_open.get().is_some_and(|intent| !intent.is_live(tree)))
            })
            .collect();
        for id in stale {
            self.retire_stale_edit(tree, id);
        }
    }

    fn reconcile_menu_pointer_focus_entries(
        &mut self,
        tree: &mut UiTree,
        scope: Option<(NodeId, SeatId)>,
    ) {
        let mut changed = SmallVec::<[_; 2]>::new();
        self.menu_pointer_focus.0.retain(|owner| {
            if scope.is_some_and(|(surface, seat)| !owner.on(surface, seat)) {
                return true;
            }
            let (device, pointer) = owner.contact;
            if !tree.is_seat_stamp_live(owner.seat)
                || tree.pointer_device_seat(device) != owner.seat.seat
                || tree.focus_revision_for_seat(owner.seat.seat) != owner.focus_revision
                || tree.kind(owner.surface).is_none()
                || !tree.window_has_focus(owner.surface)
                || !tree.pointer_hover_eligible_for_device(device, pointer)
                || tree.pointer_capture_for_device(device, pointer).is_some()
            {
                return false;
            }
            let hit = tree.pointer_hit_in_for_device(owner.surface, device, pointer);
            if hit == owner.hit {
                return true;
            }
            changed.push((*owner, hit));
            false
        });
        for (owner, hit) in changed {
            self.update_menu_hover(tree, owner.surface, owner.contact, hit);
        }
    }

    pub(in crate::runtime) fn advance_menu_corridors(&mut self, tree: &mut UiTree) {
        self.reconcile_popup_presses(tree);
        self.menu_pointer_focus
            .0
            .retain(|owner| tree.is_seat_stamp_live(owner.seat));
        while let Some((surface, contact, hit)) = tree.take_rested_submenu_pointer_hover() {
            self.sync_menu_branch_hovers(tree, surface);
            self.update_menu_hover(tree, surface, contact, hit);
            let menus: SmallVec<[_; 2]> = tree
                .surface_layers(surface)
                .filter(|layer| {
                    layer.kind == LayerKind::Menu
                        && layer.safe_corridor
                        && layer.parent_layer.is_none()
                })
                .filter_map(|layer| Some(self.part_owner(layer.root)?.control))
                .collect();
            for id in menus {
                if let Behavior::Menus(menu) = &mut self.controls[id].behavior
                    && let Some(hover) = menu
                        .corridor_hovers
                        .iter_mut()
                        .find(|hover| (hover.surface, hover.contact) == (surface, contact))
                {
                    hover.settled = true;
                    self.sync_menu_deadline(tree, id);
                }
            }
        }
    }

    pub(in crate::runtime) fn advance_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        _elapsed: Duration,
    ) {
        let now = self.timed.now(tree);
        if let Some(panel) = self.open_menu_content(tree, id)
            && let Some(surface) = tree.layer_surface(panel)
        {
            self.sync_submenu_hover(tree, id, surface, panel);
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        let hold = menu
            .context_hold
            .take_if(|hold| hold.deadline <= now || !hold.is_live(tree));
        let leave = menu.hover_leave.take_if(|leave| leave.deadline <= now);
        let hover = menu.hover.take_if(|hover| hover.deadline <= now);
        let mut settled = SmallVec::<[_; 2]>::new();
        menu.corridor_hovers.retain(|sample| {
            if sample.settled {
                settled.push(*sample);
            }
            !sample.settled
        });
        self.sync_menu_deadline(tree, id);

        for sample in settled {
            let (device, pointer) = sample.contact;
            if !sample.hit.is_live_in(tree)
                || !sample.trigger.is_live_in(tree)
                || !tree.window_has_focus(sample.surface)
                || !tree.pointer_hover_eligible_for_device(device, pointer)
                || tree.pointer_capture_for_device(device, pointer).is_some()
            {
                continue;
            }
            let filter = |node, _| {
                node == sample.hit.node || !crate::runtime::within(tree, node, sample.bar)
            };
            let hovered = self
                .hovered_menu_switch(
                    tree,
                    sample.surface,
                    tree.pointer_device_seat(device),
                    sample.contact,
                    sample.point,
                    sample.filtered.then_some(&filter as &HitFilter<'_>),
                )
                .filter(|(previous, target)| {
                    *previous == id && target.trigger == sample.trigger.node
                });
            self.apply_hovered_menu_switch(
                tree,
                store,
                sample.surface,
                Some(sample.contact),
                hovered,
                true,
            );
        }

        if let Some(hold) = hold {
            let current = hold.is_live(tree);
            if hold.consume_capture(tree) && current {
                self.invoke_context_menu(tree, store, hold.origin(), Some(hold.point));
                return;
            }
        }
        if let Some(leave) = leave
            && self.open_menu_content(tree, id).is_some()
            && matches!(&self.controls[id].behavior, Behavior::Menus(menu)
                if menu.presentation == leave.presentation && !menu.closing && menu.branch_hovers.is_empty())
            && leave.hover.is_eligible_in(tree)
        {
            self.close_menu(
                tree,
                store,
                id,
                MenuClose {
                    surface: leave.hover.surface.node,
                    seat: leave.hover.seat.seat,
                    source: leave.hover.contact.1.source(),
                    reason: ChangeReason::Blur,
                    ..MenuClose::default()
                },
            );
        }
        let Some(hover) = hover.filter(|&hover| self.valid_menu_hover(tree, hover)) else {
            return;
        };
        let surface = hover.surface;
        let target = hover.target;
        let next = self.submenu_hover_target(tree, surface, id, target);
        let child = self.open_child_menu(tree, surface, id);
        if let Some(child) = child {
            let panel = self
                .open_menu_content(tree, child)
                .expect("open child menu");
            self.sync_submenu_hover(tree, child, surface, panel);
            if self.submenu_hover_is_held(child) {
                return;
            }
        }
        let seat = tree.pointer_device_seat(hover.contact.0);
        let source = hover.contact.1.source();
        if let Some(next) = next {
            let _ = self.open_menu(
                tree,
                store,
                next,
                MenuIntent {
                    surface,
                    target,
                    seat,
                    source,
                    point: None,
                    open: true,
                    completion: None,
                    hover: Some(hover),
                    focus: MenuInitialFocus::FirstEnabled,
                    instant: false,
                },
            );
        } else if let Some(child) = child
            && self.controls[child].part(TRIGGER) != Some(target)
        {
            self.close_menu(
                tree,
                store,
                child,
                MenuClose {
                    surface,
                    seat,
                    source,
                    reason: ChangeReason::Blur,
                    after: Some(MenuAfter::FocusHovered(hover)),
                    ..MenuClose::default()
                },
            );
        }
    }

    fn hovered_menu_switch(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        contact: PointerContact,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<(ControlId, MenuTarget)> {
        let top = tree.surface_layers(surface).rfind(|layer| {
            layer.kind == LayerKind::Menu
                && tree.eligibility(layer.root).is_focus_eligible()
                && tree.layer_applies_at(layer.root, point)
        })?;
        // Find the top-level popup even when one of its submenus is active.
        let mut active = top;
        while let Some(parent) = active.parent_layer.and_then(|parent| {
            tree.layers()
                .paint_order_in(surface)
                .find(|layer| layer.root == parent && layer.kind == LayerKind::Menu)
        }) {
            active = parent;
        }
        let previous = self.part_owner(active.root)?.control;
        let (device, pointer) = contact;
        if let Some(anchor) = active.anchor
            && tree
                .pointer_hit_in_for_device(surface, device, pointer)
                .is_some_and(|hit| {
                    std::iter::successors(Some(hit), |&node| tree.parent(node))
                        .any(|node| node == anchor)
                })
        {
            return None;
        }
        if self
            .menu_bar_presses
            .get(&(surface, contact))
            .is_some_and(|press| press.bar.is_some() && !press.armed && press.holds_capture(tree))
        {
            return None;
        }
        let hit = tree.menu_bar_hit_test_for_device(surface, top.root, contact, point, filter)?;
        let (next, trigger) = self.target(tree, hit)?;
        if previous == next
            || self.controls[next].part(TRIGGER) != Some(trigger)
            || !tree.eligibility(trigger).is_focus_eligible()
            || !self.menu_trigger_enabled(tree, next, trigger)
            || !self.controls[next].writable()
            || self.controls[next].secret
        {
            return None;
        }
        let scope = if let Some(bar) = self.enclosing_menu(tree, self.controls[next].root)
            && self.controls[bar].spec.kind == ControlKind::MenuBar
            && self.menu_items(bar).contains(&trigger)
            && self.enclosing_menu(tree, self.controls[previous].root) == Some(bar)
        {
            MenuSwitchScope::Bar(bar)
        } else if self.same_menu_group(tree, previous, next) {
            MenuSwitchScope::Group { previous, next }
        } else {
            return None;
        };
        Some((
            previous,
            MenuTarget {
                scope,
                trigger,
                trigger_identity: tree.semantics_id(trigger),
                surface,
                seat,
                source: contact.1.source(),
                hover: tree
                    .pointer_capture_for_device(device, pointer)
                    .is_none()
                    .then(|| MenuHover {
                        surface,
                        contact,
                        target: trigger,
                        identity: tree.semantics_id(trigger),
                        parent: None,
                        deadline: self.timed.now(tree),
                    }),
                focus: MenuInitialFocus::FirstEnabled,
                point: None,
            },
        ))
    }

    pub(super) fn same_menu_group(
        &self,
        tree: &UiTree,
        previous: ControlId,
        next: ControlId,
    ) -> bool {
        let (Some(previous), Some(next)) = (self.controls.get(previous), self.controls.get(next))
        else {
            return false;
        };
        let (Behavior::Menus(active), Behavior::Menus(candidate)) =
            (&previous.behavior, &next.behavior)
        else {
            return false;
        };
        active.popup()
            && candidate.popup()
            && !active.group.is_empty()
            && active.group == candidate.group
            && tree.parent(previous.root) == tree.parent(next.root)
            && self.enclosing_menu(tree, previous.root).is_none()
    }

    pub(super) fn cancel_blurred_menu_intents(&mut self, tree: &mut UiTree, surface: NodeId) {
        let pending: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                let control = &self.controls[id];
                matches!(&control.behavior, Behavior::Menus(menu)
                if menu.pending_open.get().is_some_and(|pending| pending.is_on_surface(surface)))
                    && control.draft.as_ref().is_some_and(|draft| {
                        matches!(
                            draft.source,
                            ChangeSource::Mouse
                                | ChangeSource::Touch
                                | ChangeSource::Pen
                                | ChangeSource::Ray3D
                        )
                    })
            })
            .collect();
        for id in pending {
            self.cancel(tree, id, true);
            self.project(tree, id);
        }
        let passive: SmallVec<[_; 4]> = tree
            .surface_layers(surface)
            .filter(|layer| layer.kind == LayerKind::Menu && !layer.occlude)
            .filter_map(|layer| self.part_owner(layer.root).map(|owner| owner.control))
            .collect();
        for id in passive {
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.detached = true;
                self.project(tree, id);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuHover {
    pub(super) surface: NodeId,
    pub(super) contact: PointerContact,
    pub(super) target: NodeId,
    identity: u64,
    pub(super) parent: Option<MenuLayer>,
    deadline: Duration,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuCorridorHover {
    contact: PointerContact,
    surface: NodeId,
    point: [f32; 2],
    bar: NodeId,
    hit: OccupantId,
    trigger: OccupantId,
    filtered: bool,
    settled: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuLeave {
    hover: HoverEntry<()>,
    presentation: u64,
    deadline: Duration,
}

#[derive(Default, Debug)]
pub(in crate::runtime) struct MenuPointerFocusTable(SmallVec<[MenuPointerFocus; 2]>);

#[derive(Clone, Copy, Debug)]
struct MenuPointerFocus {
    surface: NodeId,
    contact: PointerContact,
    seat: SeatStamp,
    hit: Option<NodeId>,
    focus_revision: u64,
}

impl MenuPointerFocus {
    fn on(self, surface: NodeId, seat: SeatId) -> bool {
        self.surface == surface && self.seat.seat == seat
    }
}

pub(super) fn menu_scope_eligible(tree: &UiTree, target: NodeId, scope: NodeId) -> bool {
    for node in std::iter::successors(Some(target), |&node| tree.parent(node)) {
        if !tree.eligibility(node).is_focus_eligible() {
            return false;
        }
        if node == scope {
            return true;
        }
    }
    false
}
