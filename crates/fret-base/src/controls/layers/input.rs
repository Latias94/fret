use crate::{EditKey, controls::pointer_lease::PointerRoute};

use super::*;

impl RoutedInput<'_> {
    pub(in crate::runtime) fn pointer_route(&self) -> PointerRoute<'_> {
        PointerRoute {
            surface: self.surface,
            seat: self.seat,
            device: self.pointer_device,
            event: self.event,
            target: self.target,
            capture_token_before: self.capture_token_before,
            gesture_before: self.gesture_before,
            composing: self.composing,
            cleanup_only: self.cleanup_only,
        }
    }
}

impl BaseRuntime {
    /// Returns whether this route handled the input and whether it dismissed a click-through layer.
    pub(in crate::runtime) fn route_layers(&mut self, input: &mut RoutedInput<'_>) -> (bool, bool) {
        let passive_motion =
            input.cleanup_only && matches!(input.event, InputEvent::PointerMove { .. });
        if matches!(
            input.event,
            InputEvent::Wheel { .. }
                | InputEvent::TrackpadScroll { .. }
                | InputEvent::PointerMove {
                    id: PointerId::Touch(_),
                    ..
                }
        ) && !passive_motion
        {
            self.sync_overlay_layout(input.tree, input.surface);
        } else if !passive_motion {
            self.validate_pending_layer_closes(input.tree, input.surface);
        }
        let attempts = if input.defer_dismissals || passive_motion {
            SmallVec::new()
        } else {
            let authored: SmallVec<[_; 4]> = input
                .tree
                .surface_layers(input.surface)
                .filter(|layer| {
                    layer.kind == LayerKind::Modal && layer.dismiss_open_target.is_some()
                })
                .map(|layer| layer.root)
                .collect();
            input.tree.take_matching_dismiss_attempts(|attempt| {
                attempt.surface == input.surface
                    && (!input.cleanup_only || attempt.reason == DismissReason::Blur)
                    && !authored.contains(&attempt.root)
                    && self.part_owner(attempt.root).is_some_and(|owner| {
                        matches!(self.controls[owner.control].behavior, Behavior::Layers(_))
                    })
            })
        };
        let mut consumed = false;
        let mut click_through_dismissed = false;
        let mut dismissed: SmallVec<[NodeId; 4]> = SmallVec::new();
        for attempt in attempts {
            if let Some(owner) = self.part_owner(attempt.root) {
                let click_through = input
                    .tree
                    .surface_layers(input.surface)
                    .find(|layer| layer.root == attempt.root)
                    .is_some_and(|layer| layer.click_through_dismiss)
                    && attempt.reason == DismissReason::PointerDownOutside
                    && matches!(input.event, InputEvent::PointerUp { .. })
                    && input
                        .tree
                        .input_activation()
                        .is_some_and(|target| !within(input.tree, target, attempt.root));
                let handled = self.dismiss_layers(input.tree, input.store, owner.control, attempt);
                if click_through {
                    click_through_dismissed |= handled;
                } else {
                    consumed |= handled;
                }
                dismissed.push(attempt.root);
            }
        }
        let seat = input.seat;
        if !input.cleanup_only {
            consumed |= self.route_attached_context(input, seat);
        }
        let mut ids: SmallVec<[ControlId; 8]> = self
            .timed
            .iter()
            .copied()
            .filter(|&id| {
                let control = &self.controls[id];
                matches!(&control.behavior, Behavior::Layers(layers) if layers.hover_kind())
                    && input.tree.interaction_root(control.root) == input.surface
            })
            .collect();
        for layer in input.tree.layers().paint_order_in(input.surface) {
            if let Some(owner) = self.part_owner(layer.root)
                && matches!(&self.controls[owner.control].behavior, Behavior::Layers(layers)
                    if layers.hover_kind() || layers.kind == ControlKind::Popover || layers.swipe.is_some())
                && !ids.contains(&owner.control)
            {
                ids.push(owner.control);
            }
        }
        for &id in &self.anchored_overlays {
            let control = &self.controls[id];
            if matches!(&control.behavior, Behavior::Layers(layers)
                if (layers.truncation.is_some() || layers.hover.waiting_for_group)
                    && layers.hover.interested() && !layers.presented(input.tree)
                    && layers.surface(input.tree, control.root) == input.surface)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        for target in [
            input.target,
            input.before,
            input.tree.focused_for_seat(seat),
        ]
        .into_iter()
        .flatten()
        {
            for node in std::iter::successors(Some(target), |&node| input.tree.parent(node)) {
                for id in self
                    .part_owner(node)
                    .map(|owner| owner.control)
                    .into_iter()
                    .chain(self.part_decorators(node).iter().copied())
                {
                    if matches!(self.controls[id].behavior, Behavior::Layers(_))
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                }
            }
        }
        let mut hover_ids: SmallVec<[_; 4]> = SmallVec::new();
        let nearest_tooltip = input
            .target
            .and_then(|target| self.nearest_tooltip(input.tree, target));
        let now = self.timed.now(input.tree);
        for id in ids {
            let control = &mut self.controls[id];
            let trigger = control.part(TRIGGER);
            let content = control.part(CONTENT);
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            // Observe departures and bridge crossings on motion routed to the engine.
            if passive_motion && (!layers.hover_kind() || layers.close_delay.is_zero()) {
                continue;
            }
            if layers.at_edge() {
                consumed |= self.route_drawer_swipe(input, id, now);
            } else if layers.hover_kind()
                && layers.surface(input.tree, control.root) == input.surface
                && let (Some(trigger), Some(content)) = (trigger, content)
            {
                let presented = layers.presented(input.tree);
                let hover = &mut layers.hover;
                let interested = hover.interested();
                hover.sample(input.tree, input.surface, now);
                hover.update_pointer(
                    input,
                    (trigger, content),
                    layers.kind != ControlKind::Tooltip || nearest_tooltip == Some(id),
                    !layers.interactive,
                    layer_live(input.tree, content),
                    (now, layers.delay, layers.close_delay),
                );
                if !matches!(input.event, InputEvent::PointerMove { .. }) {
                    hover.reconcile_interest(
                        input.tree,
                        input.surface,
                        trigger,
                        content,
                        !layers.interactive,
                    );
                }
                let tooltip = layers.kind == ControlKind::Tooltip;
                if matches!(input.event, InputEvent::WindowFocus(true)) {
                    hover.suppressed_focus = input
                        .tree
                        .focused_for_seat(seat)
                        .filter(|&focus| within(input.tree, focus, trigger))
                        .map(|_| {
                            (
                                input.tree.seat_stamp(seat),
                                input.tree.focus_revision_for_seat(seat),
                            )
                        });
                }
                if matches!(input.event, InputEvent::WindowFocus(false)) {
                    hover.focus = None;
                } else if !input.composing {
                    hover.focus = hover_focus(
                        input.tree,
                        input.surface,
                        trigger,
                        content,
                        layers.interactive && presented,
                        hover.suppressed_focus,
                    );
                }
                if !input.cleanup_only
                    && tooltip
                    && (input
                        .tree
                        .input_activation()
                        .is_some_and(|target| within(input.tree, target, trigger))
                        || matches!(input.event, InputEvent::PointerDown { .. })
                            && input
                                .target
                                .is_some_and(|target| within(input.tree, target, trigger)))
                {
                    hover.clear_dwell();
                    hover.suppressed = true;
                    hover.suppressed_focus = hover
                        .focus
                        .map(|stamp| (stamp, input.tree.focus_revision_for_seat(stamp.seat)));
                    if let Some(intent) = DismissIntent::new(
                        input.tree,
                        EditOrigin {
                            target: content,
                            surface: input.surface,
                            seat,
                            source: input.source(),
                        },
                        ChangeReason::TriggerToggle,
                    ) {
                        self.request_layer_close(input.tree, input.store, id, trigger, intent);
                    }
                    self.project(input.tree, id);
                    continue;
                }
                if !input.cleanup_only {
                    hover_ids.push((hover.interested(), id));
                } else if interested != hover.interested() || passive_motion && hover.interested() {
                    self.project(input.tree, id);
                }
            } else if !input.cleanup_only
                && layers.kind == ControlKind::Popover
                && layers.dismiss_blur
                && let (Some(trigger), Some(content), Some(before), after) = (
                    trigger,
                    content,
                    input.before,
                    input.tree.focused_for_seat(seat),
                )
                && Some(before) != after
                && !dismissed.contains(&content)
                && !input.tree.has_pending_outside_press(content)
                && layer_live(input.tree, content)
                && in_layer_branch(input.tree, input.surface, before, trigger, content)
                && after.is_none_or(|after| {
                    !in_layer_branch(input.tree, input.surface, after, trigger, content)
                })
            {
                let origin = EditOrigin {
                    target: content,
                    surface: input.surface,
                    seat,
                    source: input.source(),
                };
                if let Some(intent) = DismissIntent::new(input.tree, origin, ChangeReason::Blur) {
                    consumed |= !matches!(
                        self.request_layer_close(input.tree, input.store, id, content, intent),
                        LayerDismiss::Rejected
                    );
                }
            }
        }
        hover_ids.sort_unstable();
        for (_, id) in hover_ids {
            self.drive_hover(input.tree, input.store, id, input.surface);
        }
        (consumed, click_through_dismissed)
    }

    fn route_drawer_swipe(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        now: Duration,
    ) -> bool {
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return false;
        };
        let Some(content) = control.part(CONTENT) else {
            return false;
        };
        let direction = SwipeDirection::from(layers.placement.side);
        let threshold = layers.swipe_threshold;
        let previous = layers.swipe;
        if previous.is_some_and(|swipe| !layers.swipe_is_current(input.tree, swipe, Some(content)))
        {
            let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
                return false;
            };
            layers.reset_swipe(input.tree);
            self.project(input.tree, id);
            return false;
        }
        if previous.is_none() {
            if !layers.swipe_enabled
                || layers.release.is_some()
                || !layer_live(input.tree, content)
                || top_modal(input.tree, input.surface, content) != Some(content)
            {
                return false;
            }
            let touch = matches!(
                input.event,
                InputEvent::PointerDown {
                    id: PointerId::Touch(_),
                    ..
                }
            );
            let owner = control
                .part(HANDLE)
                .filter(|&handle| {
                    !touch
                        || input
                            .target
                            .is_some_and(|target| within(input.tree, target, handle))
                })
                .unwrap_or(content);
            if let Some(swipe) = self.begin_drawer_swipe(input, id, content, owner, direction, now)
                && let Behavior::Layers(layers) = &mut self.controls[id].behavior
            {
                layers.swipe = Some(swipe);
                self.project(input.tree, id);
            }
            return false;
        }
        let owner = previous.map(Swipe::owner).unwrap_or(content);
        let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
            return false;
        };
        let result = route_swipe(
            input,
            &mut layers.swipe,
            owner,
            direction,
            threshold,
            owner == content,
            now,
        );
        if result.changed {
            if let Some(release) = result.release {
                layers.release = Some(release);
            } else if layers.swipe.is_none() {
                layers.recover_swipe(input.tree, previous);
            } else if layers.swipe.is_some_and(|swipe| swipe.claimed) {
                layers.recovery = None;
            }
            self.project(input.tree, id);
        }
        if let Some(release) = result.release {
            let close = DismissIntent::new(
                input.tree,
                EditOrigin {
                    target: content,
                    surface: input.surface,
                    seat: release.lease.seat(),
                    source: release.lease.pointer().source(),
                },
                ChangeReason::Drag,
            );
            let proposed = close.is_some_and(|intent| {
                matches!(
                    self.request_layer_close(input.tree, input.store, id, owner, intent),
                    LayerDismiss::Proposed(_)
                )
            });
            if !proposed {
                if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
                    let release = layers.release.take();
                    layers.recover_swipe(input.tree, release);
                }
                self.project(input.tree, id);
            }
        }
        result.consumed
    }

    pub(in crate::runtime) fn activate_attached_popover(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        origin: EditOrigin,
    ) -> Option<EditKey> {
        let (anchor, id) = std::iter::successors(Some(origin.target), |&node| tree.parent(node))
            .find_map(|anchor| {
                self.part_decorators(anchor).iter().copied().find_map(|id| {
                    let control = &self.controls[id];
                    (control.spec.kind == ControlKind::Popover && control.decorator_route.is_none())
                        .then_some((anchor, id))
                })
            })?;
        self.activate_layers(
            tree,
            store,
            origin.surface,
            id,
            anchor,
            origin.seat,
            origin.source,
        )
    }

    fn route_attached_context(&mut self, input: &mut RoutedInput<'_>, seat: SeatId) -> bool {
        if !input.physical_pointer
            || !matches!(
                input.event,
                InputEvent::PointerDown {
                    button: PointerButton::Secondary,
                    ..
                }
            )
        {
            return false;
        }
        let Some((target, id)) =
            std::iter::successors(input.target, |&node| input.tree.parent(node)).find_map(|node| {
                self.part_decorators(node).iter().copied().find_map(|id| {
                    let control = &self.controls[id];
                    (control.spec.kind == ControlKind::Popover
                        && control.decorator_route.as_deref() == Some("context"))
                    .then_some((node, id))
                })
            })
        else {
            return false;
        };
        if !input
            .tree
            .can_interact_for_seat(input.surface, seat, target, Interaction::Activate)
        {
            return false;
        }
        let source = input.source();
        self.write_layer(
            input.tree,
            input.store,
            LayerWrite {
                id,
                target,
                surface: input.surface,
                seat,
                source,
                open: true,
                allow_unavailable: false,
                dismiss: None,
                reason: fret_core::ChangeReason::TriggerToggle,
            },
        )
        .is_some()
    }
}

fn in_layer_branch(
    tree: &UiTree,
    surface: NodeId,
    node: NodeId,
    trigger: NodeId,
    content: NodeId,
) -> bool {
    if within(tree, node, trigger) || within(tree, node, content) {
        return true;
    }
    let mut layers = tree.layers().paint_order_in(surface);
    let Some(mut child) = layers.rfind(|layer| within(tree, node, layer.root)) else {
        return false;
    };
    while let Some(parent) = child.parent_layer {
        if parent == content {
            return true;
        }
        let Some(next) = tree
            .layers()
            .paint_order_in(surface)
            .find(|layer| layer.root == parent)
        else {
            return false;
        };
        child = next;
    }
    false
}
