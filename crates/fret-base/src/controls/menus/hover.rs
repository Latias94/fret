use fret_core::input::InputDeviceId;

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
        if let InputEvent::PointerMove { point, .. } = *event
            && let Some(contact) = contact
            && let Some(press) = self.menu_bar_presses.get_mut(&(surface, contact))
        {
            press.armed |= press.moved(point);
        }
        if matches!(
            event,
            InputEvent::Wheel { .. } | InputEvent::TrackpadScroll { .. }
        ) && self
            .menu_pointer_focus
            .is_some_and(|focus| focus.surface == surface)
        {
            if filter.is_some() {
                tree.reconcile_pointer_hover_with_hit_filter(surface, filter);
            }
            self.reconcile_menu_pointer_focus(tree);
        }
        if matches!(
            event,
            InputEvent::KeyDown { .. } | InputEvent::Navigate { .. } | InputEvent::TextCommit(_)
        ) && self
            .menu_pointer_focus
            .is_some_and(|focus| focus.surface == surface)
        {
            self.menu_pointer_focus = None;
        }
        let invalid: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                let Behavior::Menus(menu) = &self.controls[id].behavior else {
                    return false;
                };
                let Some(hover) = menu.pending_open.as_ref().and_then(|pending| pending.hover)
                else {
                    return false;
                };
                if hover.surface != surface {
                    return false;
                }
                match *event {
                    InputEvent::WindowFocus(false) => true,
                    InputEvent::PointerLeave { .. }
                    | InputEvent::PointerCancel { .. }
                    | InputEvent::PointerDown { .. } => contact == Some(hover.contact),
                    InputEvent::PointerMove { id, .. } if contact == Some(hover.contact) => {
                        !self.valid_menu_hover(tree, hover)
                            || tree
                                .pointer_hit_in_for_device(surface, device, id)
                                .and_then(|hit| self.current_menu_item(tree, hit))
                                != Some((hover.parent.id, hover.target))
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
                if tree.pointer_hover_eligible(id)
                    && (tree.pointer_capture_for_device(device, id).is_none()
                        || self.menu_bar_press(tree, surface, (device, id)).is_some()) =>
            {
                Some((id, point))
            }
            _ => None,
        };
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
            self.cancel_menu_hover(surface, contact);
            if let InputEvent::PointerLeave { id } = *event
                && tree.pointer_hover_eligible(id)
            {
                self.update_menu_hover(tree, surface, (device, id), None);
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
        let mut hovered = motion.and_then(|(id, point)| {
            self.hovered_menu_switch(tree, surface, event.seat(), (device, id), point, filter)
        });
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
                        motion.is_some()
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

    fn cancel_menu_hover(&mut self, surface: NodeId, contact: Option<PointerContact>) {
        self.timed.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            if let Behavior::Menus(menu) = &mut control.behavior
                && menu.hover.as_ref().is_some_and(|hover| {
                    hover.surface == surface
                        && contact.is_none_or(|contact| contact == hover.contact)
                })
            {
                menu.hover = None;
                return menu.hover_leave.is_some() || menu.context_hold.is_some();
            }
            true
        });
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
        if hit.is_some()
            || self
                .menu_pointer_focus
                .is_some_and(|owner| owner.surface == surface && owner.contact == contact)
        {
            self.menu_pointer_focus = None;
        }
        let (device, pointer) = contact;
        self.schedule_menu_hover_leaves(tree, surface, contact, hit);
        let raw_hit = hit;
        let hit = hit.and_then(|hit| self.current_menu_item(tree, hit));
        self.timed.retain(|&id| {
            let Some(control) = self.controls.get_mut(id) else {
                return false;
            };
            if let Behavior::Menus(menu) = &mut control.behavior
                && menu
                    .hover
                    .as_ref()
                    .is_some_and(|hover| hover.surface == surface && hover.contact == contact)
            {
                if hit == menu.hover.as_ref().map(|hover| (id, hover.target)) {
                    return true;
                }
                menu.hover = None;
                return menu.hover_leave.is_some() || menu.context_hold.is_some();
            }
            true
        });
        let Some((parent, target)) = hit else {
            return;
        };
        let child = self.open_child_menu(tree, surface, parent);
        let next = self.submenu_hover_target(tree, surface, parent, target);
        let protected = next.is_none()
            && child
                .and_then(|child| self.controls[child].part(TRIGGER))
                .is_some_and(|anchor| {
                    anchor != target && tree.pointer_hovers_for_device(device, pointer, anchor)
                });
        if protected {
            return;
        }
        if (child.is_none() || next.is_some())
            && tree.set_focus_for_seat(surface, SeatId::PRIMARY, target)
        {
            self.menu_pointer_focus = Some(MenuPointerFocus {
                surface,
                contact,
                hit: raw_hit,
                focus_revision: tree.focus_revision_for_seat(SeatId::PRIMARY),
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
        if menu.closing || menu.hover.is_some() || !self.timed.insert(tree, parent, control.root) {
            return;
        }
        menu.hover = Some(MenuHover {
            surface,
            contact,
            target,
            identity: tree.semantics_id(target),
            parent: parent_layer,
            remaining: SUBMENU_DELAY,
        });
        tree.request_anim_frame(target);
    }

    fn schedule_menu_hover_leaves(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        contact: PointerContact,
        hit: Option<NodeId>,
    ) {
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
            let keep_open = self.hit_in_hovered_branch(tree, id, surface, panel, hit);
            let control = &mut self.controls[id];
            let Behavior::Menus(menu) = &mut control.behavior else {
                continue;
            };
            if !menu.opening.as_ref().is_some_and(|opening| opening.hovered) || menu.closing {
                continue;
            }
            if keep_open {
                menu.hover_leave = None;
            } else if menu.hover_leave.is_none() && self.timed.insert(tree, id, control.root) {
                menu.hover_leave = Some(MenuLeave {
                    surface,
                    contact,
                    presentation: menu.presentation,
                    remaining: SUBMENU_DELAY,
                });
                tree.request_anim_frame(panel);
            }
        }
    }

    fn hit_in_hovered_branch(
        &self,
        tree: &UiTree,
        id: ControlId,
        surface: NodeId,
        panel: NodeId,
        hit: Option<NodeId>,
    ) -> bool {
        hit.is_some_and(|hit| {
            let within = |ancestor| {
                std::iter::successors(Some(hit), |&node| tree.parent(node))
                    .any(|node| node == ancestor)
            };
            if within(panel) || self.controls[id].part(TRIGGER).is_some_and(within) {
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
        self.valid_menu_parent(tree, hover.surface, hover.parent)
            && tree.semantics_id(hover.target) == hover.identity
            && tree.window_has_focus(hover.surface)
            && tree.pointer_hover_eligible(pointer)
            && tree.pointer_capture_for_device(device, pointer).is_none()
            && tree
                .pointer_hit_in_for_device(hover.surface, device, pointer)
                .and_then(|hit| self.current_menu_item(tree, hit))
                == Some((hover.parent.id, hover.target))
    }

    pub(in crate::runtime) fn reconcile_menu_pointer_focus(&mut self, tree: &mut UiTree) {
        let Some(owner) = self.menu_pointer_focus else {
            return;
        };
        let (device, pointer) = owner.contact;
        if tree.focus_revision_for_seat(SeatId::PRIMARY) != owner.focus_revision
            || !tree.window_has_focus(owner.surface)
            || !tree.pointer_hover_eligible(pointer)
            || tree.pointer_capture_for_device(device, pointer).is_some()
        {
            self.menu_pointer_focus = None;
            return;
        }
        let hit = tree.pointer_hit_in_for_device(owner.surface, device, pointer);
        if hit != owner.hit {
            self.update_menu_hover(tree, owner.surface, owner.contact, hit);
        }
    }

    pub(in crate::runtime) fn advance_menu_corridors(&mut self, tree: &mut UiTree) {
        while let Some((surface, contact, hit)) = tree.take_rested_submenu_pointer_hover() {
            if contact.1.source() == ChangeSource::Mouse {
                self.update_menu_hover(tree, surface, contact, hit);
            }
        }
    }

    pub(in crate::runtime) fn advance_menus(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Menus(menu) = &mut control.behavior
            && let Some(hold) = &mut menu.context_hold
        {
            let (device, pointer) = hold.contact;
            if !tree.window_has_focus(hold.surface)
                || tree.semantics_id(hold.target) != hold.identity
                || !tree.can_interact_in(hold.surface, hold.target, Interaction::Pointer)
                || tree.pointer_capture_for_device(device, pointer) != hold.capture
            {
                menu.context_hold = None;
            } else {
                hold.remaining = hold.remaining.saturating_sub(elapsed);
                if !hold.remaining.is_zero() {
                    tree.request_anim_frame(hold.target);
                    return;
                }
                let hold = *hold;
                menu.context_hold = None;
                self.timed.remove(&id);
                if let Some(capture) = hold.capture {
                    let _ =
                        tree.release_pointer_capture_for_device(device, pointer, capture.target);
                }
                self.invoke_context_menu(
                    tree,
                    store,
                    hold.surface,
                    SeatId::PRIMARY,
                    pointer.source(),
                    hold.target,
                    Some(hold.point),
                );
                return;
            }
        }
        let Some(panel) = self.open_menu_content(tree, id) else {
            self.timed.remove(&id);
            return;
        };
        if let Behavior::Menus(menu) = &mut self.controls[id].behavior
            && let Some(mut leave) = menu.hover_leave.take()
        {
            let (device, pointer) = leave.contact;
            leave.remaining = leave.remaining.saturating_sub(elapsed);
            if leave.presentation == menu.presentation
                && tree.window_has_focus(leave.surface)
                && tree.pointer_hover_eligible(pointer)
                && !self.hit_in_hovered_branch(
                    tree,
                    id,
                    leave.surface,
                    panel,
                    tree.pointer_hit_in_for_device(leave.surface, device, pointer),
                )
            {
                if leave.remaining.is_zero() {
                    self.close_menu(
                        tree,
                        store,
                        id,
                        MenuClose {
                            surface: leave.surface,
                            source: pointer.source(),
                            reason: ChangeReason::Blur,
                            ..MenuClose::default()
                        },
                    );
                } else if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                    menu.hover_leave = Some(leave);
                    tree.request_anim_frame(panel);
                }
            }
        }
        let Behavior::Menus(menu) = &self.controls[id].behavior else {
            return;
        };
        let Some(mut hover) = menu.hover else {
            if menu.hover_leave.is_none() {
                self.timed.remove(&id);
            }
            return;
        };
        let next = self.submenu_hover_target(tree, hover.surface, id, hover.target);
        let child = self.open_child_menu(tree, hover.surface, id);
        let valid = if next.is_some() {
            self.valid_menu_hover(tree, hover)
        } else {
            child.is_some_and(|child| self.controls[child].part(TRIGGER) != Some(hover.target))
                && self.valid_menu_hover(tree, hover)
        };
        hover.remaining = hover.remaining.saturating_sub(elapsed);
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return;
        };
        if valid && !hover.remaining.is_zero() {
            menu.hover = Some(hover);
            tree.request_anim_frame(hover.target);
            return;
        }
        menu.hover = None;
        if menu.hover_leave.is_none() {
            self.timed.remove(&id);
        }
        if !valid {
            return;
        }
        let surface = hover.surface;
        let target = hover.target;
        let seat = SeatId::PRIMARY;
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
        } else if let Some(child) = child {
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
        if self
            .menu_bar_presses
            .get(&(surface, contact))
            .is_some_and(|press| press.bar.is_some() && !press.armed)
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
                hover: None,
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
        let pending: SmallVec<[_; 4]> = self.active_edits.iter().copied().filter(|&id| {
            let control = &self.controls[id];
            matches!(&control.behavior, Behavior::Menus(menu)
                if menu.pending_open.is_some() && menu.opening.as_ref().is_some_and(|opening| opening.surface == surface))
                && control.draft.as_ref().is_some_and(|draft| matches!(draft.source, ChangeSource::Mouse | ChangeSource::Touch | ChangeSource::Pen | ChangeSource::Ray3D))
        }).collect();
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
    pub(super) parent: MenuLayer,
    remaining: Duration,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MenuLeave {
    surface: NodeId,
    contact: PointerContact,
    presentation: u64,
    remaining: Duration,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct MenuPointerFocus {
    surface: NodeId,
    contact: PointerContact,
    hit: Option<NodeId>,
    focus_revision: u64,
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
