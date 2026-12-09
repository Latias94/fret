use fret_core::{OccupantId, PointerId, SeatStamp, TransactionId, input::GestureId};

use super::*;

const CONTEXT_HOLD_DELAY: Duration = Duration::from_millis(500);

impl Menus {
    pub(in crate::runtime) fn configure_context_anchor(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        value: Option<UiValue>,
        authored_focus: bool,
    ) {
        if self.kind == ControlKind::ContextMenu {
            self.context_authored_focus = authored_focus;
            self.context_anchor = value.as_ref().and_then(UiValue::as_str).map(|name| {
                let key = name.strip_prefix('#')?;
                tree.find_by_key(root, key)
                    .or_else(|| tree.find_by_key(tree.interaction_root(root), key))
            });
        }
    }
}

impl BaseRuntime {
    pub(super) fn context_menu_at(&self, tree: &UiTree, target: NodeId) -> Option<ControlId> {
        std::iter::successors(Some(target), |&node| tree.parent(node)).find_map(|node| {
            if let Some(owner) = self.part_owner(node)
                && owner.part == TRIGGER
                && self.controls[owner.control].spec.kind == ControlKind::ContextMenu
            {
                return Some(owner.control);
            }
            let id = self.control(node)?;
            let control = &self.controls[id];
            (control.spec.kind == ControlKind::ContextMenu && control.part(TRIGGER).is_none())
                .then_some(id)
        })
    }

    /// Routes a current accessibility ShowContextMenu request to the same path as pointer and keyboard input.
    pub fn show_context_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: fret_core::semantics::SemanticActionRequest,
    ) -> bool {
        request.action == A::SHOW_CONTEXT_MENU
            && request.semantics_id == tree.semantics_id(request.target)
            && self.invoke_context_menu(
                tree,
                store,
                EditOrigin {
                    target: request.target,
                    surface,
                    seat,
                    source: ChangeSource::Programmatic,
                },
                None,
            )
    }

    pub(super) fn route_context_switch(
        &mut self,
        input: &mut RoutedInput<'_>,
        point: [f32; 2],
    ) -> bool {
        let Some(contact) = input.pointer_contact() else {
            return false;
        };
        let source = input.source();
        let tree = &mut *input.tree;
        let surface = input.surface;
        let seat = input.seat;
        let Some(top) = tree
            .surface_layers(surface)
            .rfind(|layer| {
                layer.occlude
                    && tree.eligibility(layer.root).is_focus_eligible()
                    && tree.layer_applies_at(layer.root, point)
            })
            .filter(|layer| layer.kind == LayerKind::Menu)
        else {
            return false;
        };
        let Some(previous) = self
            .part_owner(top.root)
            .and_then(|owner| self.top_menu(tree, owner.control))
        else {
            return false;
        };
        if self.controls[previous].spec.kind != ControlKind::ContextMenu {
            return false;
        }
        if tree.surface_layers(surface).any(|layer| {
            layer.kind == LayerKind::Menu
                && self
                    .part_owner(layer.root)
                    .and_then(|owner| self.top_menu(tree, owner.control))
                    == Some(previous)
                && tree
                    .hit_test_with(layer.root, point, input.hit_filter)
                    .is_some()
        }) {
            return true;
        }
        let next = tree
            .menu_bar_hit_test_for_device(surface, top.root, contact, point, input.hit_filter)
            .and_then(|target| {
                let menu = self.context_menu_at(tree, target)?;
                (self.controls[menu].writable()
                    && !self.controls[menu].port.is_secret(input.store)
                    && self.menu_trigger_enabled(tree, menu, target)
                    && visible_menu_bounds(tree, surface, target)
                        .is_some_and(|bounds| bounds.contains(point[0], point[1])))
                .then_some((menu, target))
            })
            .and_then(|(menu, target)| {
                ContextInvocation::new(
                    tree,
                    menu,
                    EditOrigin {
                        surface,
                        seat,
                        source,
                        target,
                    },
                    Some(point),
                )
            });
        if self.retarget_context_close(surface, previous, next) {
            return true;
        }
        if let Some(invocation) = next.filter(|invocation| invocation.menu == previous) {
            return self.invoke_context_menu(
                tree,
                input.store,
                invocation.origin,
                invocation.point,
            );
        }
        self.close_menu(
            tree,
            input.store,
            previous,
            MenuClose {
                surface,
                seat,
                source,
                reason: ChangeReason::OutsidePress,
                after: next.map(MenuAfter::Context),
                ..MenuClose::default()
            },
        );
        true
    }

    fn retarget_context_close(
        &mut self,
        surface: NodeId,
        previous: ControlId,
        invocation: Option<ContextInvocation>,
    ) -> bool {
        for id in self.active_edits.iter().copied() {
            let control = &mut self.controls[id];
            if control.waiting_for_receipt()
                && let Some(edit) = control.edit_key()
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((key, close)) = &mut menu.completion
                && *key == edit
                && close.surface == surface
                && close.steps.last().is_some_and(|step| step.id == previous)
                && (invocation.is_some()
                    || matches!(close.after, Some(MenuAfter::Context(_)))
                    || close.reason == ChangeReason::OutsidePress)
            {
                close.after = invocation.map(MenuAfter::Context);
                return true;
            }
        }
        false
    }

    pub(super) fn invoke_context_menu(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        origin: EditOrigin,
        point: Option<[f32; 2]>,
    ) -> bool {
        let EditOrigin {
            surface,
            seat,
            source,
            target,
        } = origin;
        let Some(id) = self.context_menu_at(tree, target) else {
            return false;
        };
        let open = self.open_menu_content(tree, id);
        if !self.owns(tree, store)
            || !(tree.can_interact_for_seat(surface, seat, target, Interaction::Activate)
                || open.is_some_and(|content| tree.layer_surface(content) == Some(surface))
                    && tree.can_interact_for_seat(surface, seat, target, Interaction::Restore)
                    && !tree
                        .semantic_flags(target)
                        .contains(fret_core::semantics::SemanticsFlags::DISABLED))
        {
            return false;
        }
        if !self.controls[id].writable()
            || self.controls[id].port.is_secret(store)
            || !self.menu_trigger_enabled(tree, id, target)
        {
            return false;
        }
        let Some(placement_point) = point
            .filter(|point| point.iter().all(|value| value.is_finite()))
            .or_else(|| {
                let bounds = visible_menu_bounds(tree, surface, target)?;
                Some([
                    if rtl(tree, target) {
                        bounds.x + bounds.width
                    } else {
                        bounds.x
                    },
                    bounds.y + bounds.height,
                ])
            })
        else {
            return false;
        };
        if open.is_some() {
            let Some(invocation) = ContextInvocation::new(tree, id, origin, point) else {
                return false;
            };
            if self.retarget_context_close(surface, id, Some(invocation)) {
                return true;
            }
            if let Some(child) = self.open_child_menu(tree, surface, id) {
                if !self.retarget_context_close(surface, child, Some(invocation)) {
                    self.close_menu(
                        tree,
                        store,
                        child,
                        MenuClose {
                            surface,
                            seat,
                            source,
                            reason: ChangeReason::TriggerToggle,
                            after: Some(MenuAfter::Context(invocation)),
                            ..MenuClose::default()
                        },
                    );
                }
                return true;
            }
            let opening = MenuOpening {
                surface,
                seat,
                target,
                point: Some(placement_point),
                context: tree
                    .capture_command_context(surface, seat, Some(target))
                    .map(Arc::new),
                focus: MenuInitialFocus::FirstEnabled,
                instant: false,
                hovered: false,
            };
            return self.reposition_context_menu(tree, id, opening);
        }
        self.open_menu(
            tree,
            store,
            id,
            MenuIntent {
                surface,
                target,
                seat,
                source,
                point: Some(placement_point),
                open: true,
                completion: None,
                hover: None,
                focus: MenuInitialFocus::FirstEnabled,
                instant: false,
            },
        )
        .is_some()
    }

    fn reposition_context_menu(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        mut opening: MenuOpening,
    ) -> bool {
        let Some(content) = self.open_menu_content(tree, id) else {
            return false;
        };
        if tree.layer_surface(content) != Some(opening.surface)
            || !(tree.can_interact_for_seat(
                opening.surface,
                opening.seat,
                opening.target,
                Interaction::Activate,
            ) || tree.can_interact_for_seat(
                opening.surface,
                opening.seat,
                opening.target,
                Interaction::Restore,
            ))
        {
            return false;
        }
        let Behavior::Menus(menu) = &mut self.controls[id].behavior else {
            return false;
        };
        if menu.closing {
            return false;
        }
        let _ = tree.retire_layer(content);
        menu.open.retire();
        menu.typeahead.clear();
        if opening.context.is_none() {
            opening.context = tree
                .capture_command_context(opening.surface, opening.seat, Some(opening.target))
                .map(Arc::new);
        }
        menu.opening = Some(opening);
        self.project(tree, id);
        self.open_menu_content(tree, id).is_some()
    }

    pub(super) fn route_context_hold(&mut self, input: &mut RoutedInput<'_>) {
        let contact = match *input.event {
            InputEvent::WindowFocus(false) => None,
            _ => match input.pointer_contact() {
                Some(contact @ (_, PointerId::Touch(_))) => Some(contact),
                _ => return,
            },
        };
        let mut busy = false;
        let cancelled: SmallVec<[_; 4]> = self
            .timed
            .iter()
            .copied()
            .filter(|&id| {
                let Behavior::Menus(menu) = &self.controls[id].behavior else {
                    return false;
                };
                let Some(hold) = menu.context_hold else {
                    return false;
                };
                if hold.origin.surface != input.surface {
                    return false;
                }
                match *input.event {
                    InputEvent::PointerDown { .. } if input.pointer_device == hold.contact.0 => {
                        let same_mount = input.target.is_some_and(|target| {
                            input
                                .tree
                                .same_interaction_mount(hold.origin.target, target)
                        });
                        busy |= same_mount;
                        same_mount
                    }
                    InputEvent::WindowFocus(false) => true,
                    InputEvent::PointerMove { id, point, .. } if contact == Some(hold.contact) => {
                        (point[0] - hold.point[0]).hypot(point[1] - hold.point[1])
                            > input.tree.gesture_slop(id)
                    }
                    InputEvent::PointerUp { .. }
                    | InputEvent::PointerLeave { .. }
                    | InputEvent::PointerCancel { .. } => contact == Some(hold.contact),
                    _ => false,
                }
            })
            .collect();
        for id in cancelled {
            if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                menu.context_hold = None;
            }
            self.sync_menu_deadline(input.tree, id);
        }
        let InputEvent::PointerDown {
            button: PointerButton::Primary,
            point,
            ..
        } = *input.event
        else {
            return;
        };
        if busy || !point.iter().all(|value| value.is_finite()) {
            return;
        }
        if let (Some(contact @ (device, pointer)), Some(target)) = (contact, input.target)
            && input.tree.can_interact_for_seat(
                input.surface,
                input.seat,
                target,
                Interaction::Activate,
            )
            && let Some(id) = self.context_menu_at(input.tree, target)
            && let Some(occupant) = input.tree.occupant_id(target)
            && let Some(capture) = input.tree.pointer_capture_for_device(device, pointer)
            && let Some(owner) = input
                .tree
                .controller_capture_token_for_device(device, pointer)
                .map(ContextHoldOwner::Controller)
                .or_else(|| {
                    input
                        .tree
                        .pointer_gesture_for_device(input.surface, device, pointer, capture.button)
                        .map(ContextHoldOwner::Gesture)
                })
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
            && menu.context_hold.is_none()
        {
            menu.context_hold = Some(ContextHold {
                origin: EditOrigin {
                    surface: input.surface,
                    seat: input.seat,
                    source: pointer.source(),
                    target,
                },
                contact,
                occupant,
                seat: input.tree.seat_stamp(input.seat),
                capture,
                owner,
                point,
                deadline: self
                    .timed
                    .now(input.tree)
                    .saturating_add(CONTEXT_HOLD_DELAY),
            });
            self.sync_menu_deadline(input.tree, id);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ContextHold {
    pub(super) origin: EditOrigin,
    pub(super) contact: PointerContact,
    occupant: OccupantId,
    seat: SeatStamp,
    pub(super) capture: PointerCapture,
    owner: ContextHoldOwner,
    pub(super) point: [f32; 2],
    pub(super) deadline: Duration,
}

impl ContextHold {
    pub(super) fn owns_capture(self, tree: &UiTree) -> bool {
        let (device, pointer) = self.contact;
        self.occupant.is_live_in(tree)
            && tree.window_has_focus(self.origin.surface)
            && tree.is_seat_stamp_live(self.seat)
            && tree.pointer_device_seat(device) == self.seat.seat
            && tree.can_interact_for_seat(
                self.origin.surface,
                self.seat.seat,
                self.origin.target,
                Interaction::Pointer,
            )
            && tree.pointer_capture_for_device(device, pointer) == Some(self.capture)
            && match self.owner {
                ContextHoldOwner::Controller(token) => {
                    tree.controller_capture_token_for_device(device, pointer) == Some(token)
                }
                ContextHoldOwner::Gesture(gesture) => {
                    tree.controller_capture_token_for_device(device, pointer)
                        .is_none()
                        && tree.pointer_gesture_for_device(
                            self.origin.surface,
                            device,
                            pointer,
                            self.capture.button,
                        ) == Some(gesture)
                }
            }
    }
}

#[derive(Clone, Copy, Debug)]
enum ContextHoldOwner {
    Controller(TransactionId),
    Gesture(GestureId),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ContextInvocation {
    pub(super) menu: ControlId,
    pub(super) origin: EditOrigin,
    pub(super) point: Option<[f32; 2]>,
    target: OccupantId,
    seat: SeatStamp,
    focus_intent_revision: u64,
}

impl ContextInvocation {
    fn new(
        tree: &UiTree,
        menu: ControlId,
        origin: EditOrigin,
        point: Option<[f32; 2]>,
    ) -> Option<Self> {
        Some(Self {
            menu,
            origin,
            point,
            target: tree.occupant_id(origin.target)?,
            seat: tree.seat_stamp(origin.seat),
            focus_intent_revision: tree.focus_intent_revision_for_seat(origin.seat),
        })
    }

    pub(super) fn is_current(self, tree: &UiTree) -> bool {
        self.target.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat)
            && tree.focus_intent_revision_for_seat(self.origin.seat) == self.focus_intent_revision
            && self.point.is_none_or(|point| {
                visible_menu_bounds(tree, self.origin.surface, self.origin.target)
                    .is_some_and(|bounds| bounds.contains(point[0], point[1]))
            })
    }
}

pub(super) fn visible_menu_bounds(
    tree: &UiTree,
    surface: NodeId,
    target: NodeId,
) -> Option<fret_render::Rect> {
    let mut bounds = tree.visual_bounds(target)?;
    for ancestor in
        std::iter::successors(tree.parent(target), |&node| tree.parent(node)).chain([surface])
    {
        let axes = if ancestor == surface {
            [true, true]
        } else {
            tree.clip_axes(ancestor)
        };
        if !axes[0] && !axes[1] {
            continue;
        }
        let clip = tree.visual_bounds(ancestor)?;
        if axes[0] {
            let right = (bounds.x + bounds.width).min(clip.x + clip.width);
            bounds.x = bounds.x.max(clip.x);
            bounds.width = right - bounds.x;
        }
        if axes[1] {
            let bottom = (bounds.y + bounds.height).min(clip.y + clip.height);
            bounds.y = bounds.y.max(clip.y);
            bounds.height = bottom - bounds.y;
        }
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
    }
    Some(bounds)
}
