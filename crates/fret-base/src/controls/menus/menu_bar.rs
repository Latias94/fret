use fret_core::behaviors::FocusScope;

use crate::controls::pointer_lease::PointerLease;

use super::*;

#[derive(Debug)]
pub(in crate::runtime) struct MenuKeyEntry {
    seat: fret_core::SeatStamp,
    bar: ControlId,
    opener: Option<fret_core::OccupantId>,
}

impl BaseRuntime {
    pub(in crate::runtime) fn route_menu_entry_key(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        event: &InputEvent,
    ) -> Option<fret_core::input::InputResponse> {
        let key = (surface, seat);
        let focus = tree.focused_for_seat(seat);
        if matches!(event, InputEvent::WindowFocus(false)) {
            self.menu_alt_presses
                .retain(|(root, _), _| *root != surface);
            self.menu_key_entries
                .retain(|(root, _), _| *root != surface);
        }
        let enter = match event {
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } => {
                self.menu_alt_presses.remove(&key);
                let modifiers = stroke.modifiers;
                if stroke.key == KeyCode::Escape && !modifiers.shortcut() && !modifiers.shift {
                    let entry = self.menu_key_entries.get(&key)?;
                    let active = tree.is_seat_stamp_live(entry.seat)
                        && focus.is_some_and(|node| {
                            self.target(tree, node)
                                .and_then(|(id, _)| self.menu_bar_for(tree, id))
                                == Some(entry.bar)
                        });
                    if !active {
                        self.menu_key_entries.remove(&key);
                        return None;
                    }
                    if self.bar_popup(tree, entry.bar).is_some() {
                        return None;
                    }
                    let entry = self.menu_key_entries.remove(&key)?;
                    if let Some(opener) = entry.opener.filter(|opener| opener.is_live_in(tree)) {
                        let _ = tree.set_focus_for_seat(surface, seat, opener.node);
                    } else {
                        tree.clear_focus_for_seat(seat);
                    }
                    return Some(menu_key_response(tree, seat));
                }
                if stroke.key == KeyCode::Modifier
                    && modifiers.alt
                    && !modifiers.ctrl
                    && !modifiers.shift
                    && !modifiers.meta
                {
                    self.menu_alt_presses.insert(key, tree.seat_stamp(seat));
                }
                stroke.key == KeyCode::Function(10) && !modifiers.shortcut() && !modifiers.shift
            }
            InputEvent::KeyUp { stroke } if stroke.key == KeyCode::Modifier => self
                .menu_alt_presses
                .remove(&key)
                .is_some_and(|stamp| tree.is_seat_stamp_live(stamp)),
            _ => false,
        };
        if !enter
            || !tree.window_has_focus(surface)
            || tree.input_route_policy_for_seat(surface, seat, focus.unwrap_or(surface))
                == fret_core::InputRoutePolicy::EngineOnly
        {
            return None;
        }
        let current_bar = focus
            .and_then(|node| self.target(tree, node))
            .and_then(|(id, _)| self.menu_bar_for(tree, id));
        let mut candidates: SmallVec<[_; 4]> = self
            .controls
            .iter()
            .filter_map(|(id, control)| {
                (control.spec.kind == ControlKind::MenuBar
                    && tree.interaction_root(control.root) == surface
                    && focus.is_none_or(|node| tree.same_interaction_mount(node, control.root)))
                .then_some(id)
            })
            .collect();
        candidates.sort_unstable_by_key(|&id| (current_bar != Some(id), id));
        for bar in candidates {
            if current_bar == Some(bar) {
                return Some(menu_key_response(tree, seat));
            }
            if let Some(target) = self.menu_items(bar).into_iter().find(|&node| {
                self.part_owner(node).is_none_or(|owner| {
                    owner.part != TRIGGER || self.menu_trigger_enabled(tree, owner.control, node)
                }) && tree.can_interact_for_seat(surface, seat, node, Interaction::Focus)
            }) && tree.set_focus_for_seat(surface, seat, target)
            {
                self.menu_key_entries.insert(
                    key,
                    MenuKeyEntry {
                        seat: tree.seat_stamp(seat),
                        bar,
                        opener: focus.and_then(|node| tree.occupant_id(node)),
                    },
                );
                return Some(menu_key_response(tree, seat));
            }
        }
        None
    }

    pub(super) fn sync_menu_bar_focus(&mut self, tree: &mut UiTree, bar: ControlId) {
        let items = self.menu_items(bar);
        let control = &mut self.controls[bar];
        if let Behavior::Menus(menu) = &mut control.behavior
            && menu.focus_order != items
        {
            menu.focus_order = items;
            tree.set_focus_scope(
                control.root,
                Some(FocusScope {
                    roving: true,
                    remember_last: true,
                    tab_order: menu.focus_order.to_vec(),
                    ..Default::default()
                }),
            );
        }
    }

    pub(super) fn menu_bar_for(&self, tree: &UiTree, id: ControlId) -> Option<ControlId> {
        std::iter::successors(Some(id), |&id| {
            self.enclosing_menu(tree, self.controls[id].root)
        })
        .find(|&id| self.controls[id].spec.kind == ControlKind::MenuBar)
    }

    pub(super) fn menu_bar_press(
        &self,
        tree: &UiTree,
        surface: NodeId,
        contact: PointerContact,
    ) -> Option<ControlId> {
        let press = self.menu_bar_presses.get(&(surface, contact))?;
        press.bar.filter(|_| press.holds_capture(tree))
    }

    pub(super) fn capture_menu_panel(
        &mut self,
        tree: &mut UiTree,
        bar: Option<ControlId>,
        id: ControlId,
        content: NodeId,
        surface: NodeId,
        held: &[PointerContact],
    ) {
        let Behavior::Menus(popup) = &self.controls[id].behavior else {
            return;
        };
        let presentation = popup.presentation;
        let open = popup.open.presented;
        self.menu_bar_presses.retain(|&(root, contact), press| {
            if root != surface || press.bar != bar || bar.is_none() && press.menu != id {
                return true;
            }
            if !press.is_current(tree) {
                press.lease.release(tree);
                return false;
            }
            if open && press.menu == id && press.panel.is_none() && held.contains(&contact) {
                if !press.lease.transfer_popup_press(tree, content, true) {
                    press.lease.release(tree);
                    return false;
                }
                press.panel = Some((id, presentation));
                return true;
            }
            press.lease.has_capture(tree)
        });
    }

    pub(super) fn reconcile_menu_bar_presses(&mut self, tree: &mut UiTree) {
        self.menu_bar_presses.retain(|_, press| {
            if press.holds_capture(tree) {
                return true;
            }
            press.lease.release(tree);
            false
        });
    }

    pub(super) fn route_menu_bar_press(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        if !matches!(input.event, InputEvent::PointerUp { .. }) {
            self.menu_bar_presses.retain(|_, press| {
                if !press.lease.matches_cancel(input.pointer_route())
                    && press.holds_capture(input.tree)
                {
                    true
                } else {
                    press.lease.release(input.tree);
                    false
                }
            });
        }
        let contact @ (device, pointer) = input.pointer_contact()?;
        let gesture = (input.surface, contact);
        match *input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if !input.cleanup_only
                && input
                    .tree
                    .pointer_hover_eligible_for_device(device, pointer) =>
            {
                let (id, trigger) = self.target(input.tree, input.target?)?;
                let bar = self.enclosing_menu(input.tree, self.controls[id].root);
                if self.controls[id].spec.kind != ControlKind::Menu
                    || !self.controls[id].writable()
                    || self.controls[id].secret
                {
                    return None;
                }
                let eligible = match bar {
                    Some(bar) => self.controls[bar].spec.kind == ControlKind::MenuBar,
                    None => {
                        self.controls[id].spec.kind == ControlKind::Menu
                            && self.open_menu_content(input.tree, id).is_none()
                    }
                };
                if !eligible
                    || self.controls[id].part(TRIGGER) != Some(trigger)
                    || !input.tree.can_interact_for_seat(
                        input.surface,
                        input.seat,
                        trigger,
                        Interaction::Activate,
                    )
                {
                    return None;
                }
                let mut lease = PointerLease::new_pointer_with_button(
                    input.tree,
                    input.pointer_route(),
                    trigger,
                    PointerButton::Primary,
                )?;
                if !lease.claim_popup_press(input.tree) {
                    return None;
                }
                self.menu_bar_presses.insert(
                    gesture,
                    MenuBarPress {
                        bar,
                        menu: id,
                        trigger,
                        identity: input.tree.semantics_id(trigger),
                        lease,
                        panel: None,
                        origin: point,
                        armed: false,
                    },
                );
                self.activate_menus(
                    input.tree,
                    input.store,
                    input.surface,
                    id,
                    trigger,
                    input.seat,
                    input.source(),
                    false,
                );
                Some(true)
            }
            InputEvent::PointerUp {
                point,
                button: PointerButton::Primary,
                ..
            } => {
                let press = self.menu_bar_presses.remove(&gesture)?;
                let armed = press.armed || press.moved(point);
                if press.is_current(input.tree)
                    && press.lease.accepts_release(
                        input.pointer_route(),
                        input.capture_before,
                        press.lease.owner.node,
                    )
                    && armed
                    && let Some((opened, generation)) = press.panel
                    && matches!(&self.controls[opened].behavior, Behavior::Menus(menu)
                        if menu.presentation == generation)
                    && let Some(hit) =
                        input
                            .tree
                            .hit_test_with(input.surface, point, input.hit_filter)
                    && let Some((panel, item)) = self.current_menu_item(input.tree, hit)
                    && release_allows_target(input.tree, point, item, input.hit_filter)
                    && self.top_menu(input.tree, panel) == Some(opened)
                {
                    let seat = input.seat;
                    let source = input.source();
                    if input.tree.can_interact_for_seat(
                        input.surface,
                        seat,
                        item,
                        Interaction::Activate,
                    ) {
                        let _ = input.tree.emit_cue(
                            item,
                            fret_core::input::CueTrigger::Click,
                            source,
                            seat,
                            point,
                        );
                        input.tree.with_input_origin(input.surface, seat, |tree| {
                            let _ = tree.trigger_for_seat(item, &EventKind::Click, source, seat);
                        });
                    }
                    self.handle(
                        input.tree,
                        input.store,
                        input.surface,
                        ControlInput {
                            target: item,
                            seat: input.seat,
                            source: input.source(),
                            event: ControlEvent::Activate,
                        },
                    );
                }
                Some(true)
            }
            _ => None,
        }
    }

    pub(super) fn bar_popup(&self, tree: &UiTree, bar: ControlId) -> Option<ControlId> {
        self.active_menu_child(tree, bar)
            .filter(|&id| self.open_menu_content(tree, id).is_some())
    }

    pub(super) fn switch_bar_menu(
        &mut self,
        input: &mut RoutedInput<'_>,
        bar: ControlId,
        previous: Option<ControlId>,
        next: NodeId,
    ) {
        let switch = MenuTarget {
            scope: MenuSwitchScope::Bar(bar),
            trigger: next,
            trigger_identity: input.tree.semantics_id(next),
            surface: input.surface,
            seat: input.seat,
            source: input.source(),
            hover: None,
            focus: MenuInitialFocus::FirstEnabled,
            point: None,
        };
        if let Some(id) = previous {
            if self.controls[id].part(TRIGGER) == Some(next) {
                return;
            }
            self.close_for_menu_switch(input.tree, input.store, id, switch, None);
        } else {
            self.perform_menu_switch(input.tree, input.store, switch, false);
        }
    }

    pub(super) fn close_for_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        switch: MenuTarget,
        contact: Option<PointerContact>,
    ) -> MenuCloseResult {
        self.close_menu(
            tree,
            store,
            id,
            MenuClose {
                surface: switch.surface,
                seat: switch.seat,
                source: switch.source,
                reason: ChangeReason::TriggerToggle,
                after: Some(MenuAfter::Switch {
                    target: Some(switch),
                    contact,
                }),
                ..MenuClose::default()
            },
        )
    }

    pub(super) fn perform_menu_switch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        switch: MenuTarget,
        open: bool,
    ) {
        let MenuTarget {
            scope,
            trigger,
            trigger_identity,
            surface,
            seat,
            source,
            hover,
            focus,
            point,
        } = switch;
        let valid = match scope {
            MenuSwitchScope::Bar(bar) => {
                self.controls.contains_key(bar) && self.menu_items(bar).contains(&trigger)
            }
            MenuSwitchScope::Branch(parent) => {
                self.valid_menu_parent(tree, surface, parent)
                    && self.menu_items(parent.id).contains(&trigger)
            }
            MenuSwitchScope::Group { previous, next } => {
                self.same_menu_group(tree, previous, next)
                    && self.controls[next].part(TRIGGER) == Some(trigger)
                    && self.controls[next].writable()
            }
        };
        if !valid
            || tree.semantics_id(trigger) != trigger_identity
            || hover.is_some_and(|hover| !self.valid_menu_hover(tree, hover))
            || (hover.is_none_or(|hover| hover.parent.is_none())
                && !tree.set_focus_for_seat(surface, seat, trigger))
        {
            return;
        }
        if open
            && let Some(owner) = self.part_owner(trigger)
            && matches!(
                self.controls[owner.control].spec.kind,
                ControlKind::Menu | ControlKind::ContextMenu
            )
            && self.menu_trigger_enabled(tree, owner.control, trigger)
        {
            self.open_menu(
                tree,
                store,
                owner.control,
                MenuIntent {
                    surface,
                    target: trigger,
                    seat,
                    source,
                    point,
                    open: true,
                    completion: None,
                    hover,
                    focus,
                    instant: true,
                },
            );
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum MenuSwitchScope {
    Bar(ControlId),
    Branch(MenuLayer),
    Group {
        previous: ControlId,
        next: ControlId,
    },
}

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) struct MenuBarPress {
    pub(super) bar: Option<ControlId>,
    pub(super) menu: ControlId,
    pub(super) trigger: NodeId,
    pub(super) identity: u64,
    pub(super) lease: PointerLease,
    pub(super) panel: Option<(ControlId, u64)>,
    origin: [f32; 2],
    pub(super) armed: bool,
}

impl MenuBarPress {
    fn is_current(&self, tree: &UiTree) -> bool {
        tree.semantics_id(self.trigger) == self.identity && self.lease.is_pointer_live(tree)
    }

    pub(super) fn holds_capture(&self, tree: &UiTree) -> bool {
        self.is_current(tree) && self.lease.has_capture(tree)
    }

    pub(super) fn moved(&self, point: [f32; 2]) -> bool {
        (point[0] - self.origin[0]).hypot(point[1] - self.origin[1]) >= 5.0
    }
}

#[derive(Debug)]
pub(super) struct MenuTarget {
    pub(super) scope: MenuSwitchScope,
    pub(super) trigger: NodeId,
    pub(super) trigger_identity: u64,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    pub(super) source: ChangeSource,
    pub(super) hover: Option<MenuHover>,
    pub(super) focus: MenuInitialFocus,
    pub(super) point: Option<[f32; 2]>,
}

fn menu_key_response(tree: &UiTree, seat: SeatId) -> fret_core::input::InputResponse {
    fret_core::input::InputResponse {
        consumed: true,
        target: tree.focused_for_seat(seat),
        seat,
        verdict: fret_core::input::InputRoutingVerdict::ControlDefault,
        ..Default::default()
    }
}
