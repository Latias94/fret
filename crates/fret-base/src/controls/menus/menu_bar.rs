use fret_core::behaviors::FocusScope;

use super::*;

impl BaseRuntime {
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
        press
            .bar
            .filter(|_| tree.semantics_id(press.trigger) == press.identity)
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
        self.menu_bar_presses
            .retain(|&(root, contact @ (device, pointer)), press| {
                if root != surface || press.bar != bar || bar.is_none() && press.menu != id {
                    return true;
                }
                if tree.semantics_id(press.trigger) != press.identity {
                    return false;
                }
                let live = tree.pointer_capture_for_device(device, pointer);
                if open && press.menu == id && press.panel.is_none() && held.contains(&contact) {
                    let captured = if live.is_some_and(|capture| capture.target == press.capture) {
                        tree.transfer_pointer_capture_for_device(device, pointer, content)
                    } else {
                        live.is_none()
                            && tree.capture_pointer_for_device(
                                device,
                                PointerCapture {
                                    id: pointer,
                                    target: content,
                                    button: PointerButton::Primary,
                                    pointer_lock: false,
                                    cancel_on_escape: true,
                                },
                            )
                    };
                    if !captured {
                        let _ =
                            tree.release_pointer_capture_for_device(device, pointer, press.capture);
                        return false;
                    }
                    press.capture = content;
                    press.panel = Some((id, presentation));
                    return true;
                }
                live.is_some_and(|capture| capture.target == press.capture)
            });
    }

    pub(super) fn route_menu_bar_press(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        if matches!(input.event, InputEvent::WindowFocus(false)) {
            self.menu_bar_presses
                .retain(|&(surface, _), _| surface != input.surface);
        }
        let contact @ (device, pointer) = input.pointer_contact()?;
        let gesture = (input.surface, contact);
        match *input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if input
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
                    || !input.tree.capture_pointer_for_device(
                        device,
                        PointerCapture {
                            id: pointer,
                            target: trigger,
                            button: PointerButton::Primary,
                            pointer_lock: false,
                            cancel_on_escape: true,
                        },
                    )
                {
                    return None;
                }
                self.menu_bar_presses.insert(
                    gesture,
                    MenuBarPress {
                        bar,
                        menu: id,
                        trigger,
                        identity: input.tree.semantics_id(trigger),
                        capture: trigger,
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
                if input
                    .capture_before
                    .is_some_and(|capture| capture.target == press.capture)
                    && input.target == Some(press.capture)
                    && input.tree.semantics_id(press.trigger) == press.identity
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
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. } => {
                if let Some(press) = self.menu_bar_presses.remove(&gesture) {
                    let _ = input.tree.release_pointer_capture_for_device(
                        device,
                        pointer,
                        press.capture,
                    );
                }
                None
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
    pub(super) capture: NodeId,
    pub(super) panel: Option<(ControlId, u64)>,
    origin: [f32; 2],
    pub(super) armed: bool,
}

impl MenuBarPress {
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
