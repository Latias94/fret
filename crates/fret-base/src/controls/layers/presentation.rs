use fret_core::{
    FocusMode,
    behaviors::{Layer, PlacementAdjustments, PlacementSize, PlacementTarget},
    input::ControlKeys,
};
use fret_data::patch::SubtreeBindings;

use crate::{OverlayOpenState, PortDelta, overlay::present_managed_layer, projector::activation};

use super::dismissal::DismissalInvalidation;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LayerOpening {
    surface: NodeId,
    generation: u64,
    surface_parent: Option<NodeId>,
}

impl LayerOpening {
    fn current(tree: &UiTree, content: NodeId) -> Option<Self> {
        let surface = tree.layer_surface(content)?;
        Some(Self {
            surface,
            generation: tree.layer_open_generation(content)?,
            surface_parent: tree.parent(surface),
        })
    }
}

impl Layers {
    pub(super) fn presented(&self, tree: &UiTree) -> bool {
        self.content.is_some_and(|node| layer_live(tree, node))
    }

    pub(in crate::runtime) fn modal_exit_changed(
        &self,
        tree: &UiTree,
        control: &ControlState,
    ) -> bool {
        self.modal()
            && self.requested_open
            && self.content.is_some_and(|content| {
                self.has_exit
                    != self.has_exit(
                        tree,
                        content,
                        &control.parts,
                        control.writable(),
                        !control.value_state.secret,
                    )
            })
    }

    pub(in crate::runtime) fn sync_modal_exit_bindings(
        &self,
        mount: crate::runtime::ControlMount<'_>,
        store: &mut DataStore,
    ) {
        if self.modal()
            && let Some(content) = self.content
        {
            // An exit's wrapper can become available while the modal is parked.
            let policy = if self.requested_open && !self.has_exit && !self.exit_handlers.is_empty()
            {
                SubtreeBindings::KeepActive
            } else {
                SubtreeBindings::FollowVisibility
            };
            mount.set_subtree_bindings(store, content, policy);
        }
    }

    fn has_exit(
        &self,
        tree: &UiTree,
        content: NodeId,
        parts: &[crate::PartBinding],
        writable: bool,
        public: bool,
    ) -> bool {
        if !self.modal() || writable && !self.delegate_dismiss {
            return true;
        }
        let delegates = public && self.has_exit_event(tree, content, &EventKind::Dismiss);
        delegates
            && (self.swipe_enabled
                || self.dismiss_escape
                || self.dismisses_on_backdrop(self.alert(tree, content)))
            || parts.iter().any(|binding| {
                matches!(binding.owner.part, CLOSE | AUTHORED_CLOSE | SAFE_ACTION)
                    && (self.has_exit_event(tree, binding.node, &EventKind::Click)
                        || delegates
                            && !self.delegate_close
                            && matches!(binding.owner.part, CLOSE | SAFE_ACTION))
                    && interactive_modal_close(tree, binding.node, content)
            })
    }

    pub(super) fn surface(&self, tree: &UiTree, root: NodeId) -> NodeId {
        let surface = tree.interaction_root(root);
        let Some(opening) = self.opening else {
            return surface;
        };
        if self.presented(tree) {
            if within(tree, surface, opening.surface) {
                return opening.surface;
            }
        } else if surface == opening.surface
            && let Some(parent) = tree
                .parent(surface)
                .filter(|&parent| Some(parent) != opening.surface_parent)
        {
            // The former standalone input root may still be the last dispatch root.
            return tree.interaction_root(parent);
        }
        surface
    }

    fn spec(
        &self,
        tree: &UiTree,
        surface: NodeId,
        content: NodeId,
        anchor: Option<NodeId>,
        safe: Option<NodeId>,
    ) -> Layer {
        let kind = match self.kind {
            ControlKind::Tooltip => LayerKind::Tooltip,
            ControlKind::HoverCard => LayerKind::HoverCard,
            ControlKind::Popover => LayerKind::Popover,
            ControlKind::Dialog if !self.modal() => LayerKind::Popover,
            _ => LayerKind::Modal,
        };
        let mut placement = self.placement;
        let cursor = self.cursor_follow_point();
        let target = if self.at_edge() {
            let extent = tree
                .surface_mapping(surface)
                .map(|mapping| mapping.logical_size())
                .or_else(|| {
                    tree.bounds(surface)
                        .map(|bounds| [bounds.width, bounds.height])
                })
                .filter(|extent| extent.iter().all(|value| *value > 0.0));
            if let Some([width, height]) = extent {
                let offset = self.swipe_offset().unwrap_or(0.0);
                let point = match placement.side {
                    PlacementSide::Above => [width * 0.5, offset],
                    PlacementSide::Below => [width * 0.5, height + offset],
                    PlacementSide::Left => [offset, height * 0.5],
                    PlacementSide::Right => [width + offset, height * 0.5],
                };
                if offset != 0.0 {
                    placement.adjustments.remove(match placement.side {
                        PlacementSide::Above | PlacementSide::Below => {
                            PlacementAdjustments::SLIDE_Y
                        }
                        PlacementSide::Left | PlacementSide::Right => PlacementAdjustments::SLIDE_X,
                    });
                }
                placement.side = opposite(placement.side);
                placement.align = PlacementAlign::Center;
                placement
                    .adjustments
                    .remove(PlacementAdjustments::FLIP_X | PlacementAdjustments::FLIP_Y);
                PlacementTarget::Point(point)
            } else {
                PlacementTarget::ViewportCenter
            }
        } else if self.modal() || self.kind == ControlKind::Dialog {
            PlacementTarget::ViewportCenter
        } else if let Some(point) = cursor {
            PlacementTarget::Point(point)
        } else {
            anchor.map_or(PlacementTarget::ViewportCenter, PlacementTarget::Anchor)
        };
        let alert = self.alert(tree, content);
        Layer::new(content, kind).with(|layer| {
            layer.anchor = anchor;
            layer.placement_target = Some(target);
            layer.placement = Some(placement);
            layer.initial_focus = (self.kind != ControlKind::Popover || self.auto_focus)
                .then_some(safe)
                .flatten();
            layer.initial_focus_or_root = alert;
            layer.occlude = self.interactive;
            layer.safe_corridor = self.kind == ControlKind::Popover;
            crate::overlay::apply_managed_layer_policy(
                layer,
                if kind == LayerKind::Popover {
                    crate::overlay::OverlayDismissMode::ClickThroughOutsidePress
                } else {
                    crate::overlay::OverlayDismissMode::SwallowOutsidePress
                },
            );
            if self.kind == ControlKind::Popover {
                layer.placement_size = PlacementSize::FIT_AVAILABLE_MAIN;
            }
            layer.hide_when_detached = !self.modal() && anchor.is_some();
            layer.dismiss_on_escape = self.dismiss_escape;
            layer.dismiss_on_backdrop = self.dismisses_on_backdrop(alert);
            layer.dismiss_on_blur = self.dismiss_blur;
            layer.dismiss_on_wheel = !alert && self.dismiss_wheel;
            if self.sloppy_outside_press {
                layer.outside_press = fret_core::behaviors::OutsidePressPolicy::Sloppy;
            }
            if self.modal() {
                layer.scrim_color = self.scrim;
                layer.backdrop_blur = self.scrim_blur;
                if let Some(offset) = self.swipe_offset()
                    && let Some(extent) = self.swipe_extent(tree, content)
                {
                    layer.scrim_opacity = 1.0 - (offset.abs() / extent).min(1.0);
                }
            }
        })
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn configure_layer_parts(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: crate::runtime::ControlMount<'_>,
        id: ControlId,
    ) {
        let control = &mut self.controls[id];
        let safe_focus = control
            .part(SAFE_ACTION)
            .map(|safe| (safe, mount.active_prop(store, safe, "focus-mode").is_some()));
        let trigger = control.part(TRIGGER);
        if let Behavior::Layers(layers) = &mut control.behavior {
            let spring = (control.spec.kind == ControlKind::Popover)
                .then(|| mount.active_prop(store, control.root, "spring-load-delay"))
                .flatten()
                .and_then(|value| scalar(&value))
                .and_then(|ms| Duration::try_from_secs_f64(ms / 1000.0).ok())
                .filter(|dwell| !dwell.is_zero());
            let target = spring.and(trigger);
            if let Some(old) = layers.spring_target.filter(|old| Some(*old) != target) {
                self.spring_loads.remove(&old);
                tree.set_spring_load(old, None);
            }
            layers.spring_target = target;
            if let Some((target, dwell)) = target.zip(spring) {
                self.spring_loads.insert(target, id);
                tree.set_spring_load(target, Some(fret_core::SpringLoad { dwell }));
            }
            layers.exit_handlers.clear();
            for part in &control.parts {
                let event = match part.owner.part {
                    CONTENT => EventKind::Dismiss,
                    CLOSE | AUTHORED_CLOSE | SAFE_ACTION => EventKind::Click,
                    _ => continue,
                };
                if store.has_deliverable_event(tree, part.node, &event)
                    && let Some(handler) = tree.authored_handler(part.node, &event)
                {
                    layers.exit_handlers.push((part.node, handler));
                }
            }
            let previous = std::mem::replace(&mut layers.safe_focus, safe_focus);
            if let Some((safe, authored)) = safe_focus {
                if authored {
                    tree.set_control_focus_mode(safe, None);
                    tree.set_control_activation(safe, true);
                } else if safe_focus != previous {
                    activation(tree, safe, FocusMode::All, ControlKeys::empty());
                } else {
                    tree.set_control_activation(safe, true);
                }
            }
        }
    }

    /// Returns accepted open intent and the current presentation of an overlay control.
    pub fn overlay_state(&self, tree: &UiTree, id: ControlId) -> Option<OverlayOpenState> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let Behavior::Layers(layers) = &self.controls.get(id)?.behavior else {
            return None;
        };
        Some(OverlayOpenState {
            requested_open: layers.requested_open,
            presented: layers.presented(tree),
        })
    }

    pub(in crate::runtime) fn sync_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &self.controls[id];
        if let Behavior::Layers(layers) = &control.behavior
            && let Some(pending) = layers.pending_close.get()
            && control
                .edit_key()
                .is_some_and(|key| pending.matches_key(&key))
        {
            let surface = layers.surface(tree, control.root);
            let content = control.part(CONTENT);
            let trigger = control.part(TRIGGER);
            let anchor_changed = !layers.modal()
                && (layers.trigger != trigger.and_then(|node| tree.occupant_id(node))
                    || trigger.is_some_and(|node| !anchor_visible(tree, surface, node)));
            let invalidation = pending.invalidation(tree, surface, content);
            if layers.content != content
                || anchor_changed
                || invalidation.is_some()
                || tree
                    .semantic_flags(control.root)
                    .intersects(Flags::HIDDEN | Flags::DISABLED)
            {
                self.cancel_layer_close(
                    tree,
                    id,
                    invalidation == Some(DismissalInvalidation::Blocked),
                );
            }
        }
        let blocked = self.controls[id].spec.kind == ControlKind::Tooltip
            && self.controls[id]
                .decorator_anchor
                .is_some_and(|anchor| self.anchor_has_open_popover(tree, anchor));
        let now = self.timed.now(tree);
        let control = &mut self.controls[id];
        let root = control.root;
        let content = control.part(CONTENT);
        let handle = control.part(HANDLE).or(content);
        let trigger = control
            .part(TRIGGER)
            .filter(|&node| tree.kind(node).is_some());
        let safe = control
            .part(SAFE_ACTION)
            .filter(|&node| content.is_some_and(|content| within(tree, node, content)));
        let mut requested = control.controlled_value().accepted.as_bool() == Some(true);
        let revision = control.revision;
        let key = control.edit_key();
        let issue = control.issue.is_some();
        let draft_busy = hover::hover_draft_busy(control);
        let bound = matches!(control.port, crate::ValuePort::TwoWay { .. });
        let writable = control.writable();
        let public = !control.value_state.secret;
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        layers.hover.reposition_cursor = false;
        let was_presented = layers.opening.is_some();
        let was_requested = layers.requested_open;
        layers.reconcile_swipe(tree, content);
        if layers.content != content {
            if let Some(previous) = layers.content {
                tree.set_control_description_anchor(previous, None);
                tree.unregister_layer(previous);
            }
            layers.restore_popover_autofocus(tree);
            layers.autofocus_handled = false;
            layers.content = content;
            layers.opening = None;
            layers.reset_swipe(tree);
            if !layers.close_delay.is_zero() {
                layers.hover = Hover::default();
            }
        }
        let Some(content) = content else {
            self.anchored_overlays.remove(&id);
            self.timed.remove(&id);
            self.sync_wrapped_trigger(tree, id);
            return;
        };
        let surface = layers.surface(tree, root);
        let trigger_identity = trigger.and_then(|node| tree.occupant_id(node));
        let live = tree.layer_surface(content) == Some(surface) && layer_live(tree, content);
        if let Some(pending) = layers
            .pending_close
            .take_if(|pending| issue || !live || !key.is_some_and(|key| pending.matches_key(&key)))
        {
            let accepted = key.is_none() && !requested && !issue;
            let accept = accepted && pending.invalidation(tree, surface, Some(content)).is_none();
            let committed = if let Some(attempt) = pending.payload.attempt {
                tree.resolve_managed_dismiss_attempt(attempt, accept) && accept
            } else {
                accept
            };
            if accepted && !committed && live {
                layers.guarded_revision = Some(revision);
                control.value_state.source = pending.payload.previous_source;
                control.value_state.reason = pending.payload.previous_reason;
                self.delta.ports.retain(|change| {
                    !matches!(change, PortDelta::ValueChanged {
                        control, current: UiValue::Bool(false), revision: changed_revision, ..
                    } if *control == id && *changed_revision == revision)
                });
            }
            if !committed && let Some(release) = layers.release.take() {
                layers.recover_swipe(tree, Some(release));
            }
            if issue && layers.hover_kind() && layers.hover.automatic && !layers.hover.interested()
            {
                layers.hover.close_attempted = true;
            }
        }
        if layers.guarded_revision != Some(revision) {
            layers.guarded_revision = None;
        } else {
            control.value_state.accepted = UiValue::Bool(true);
            requested = true;
        }
        let live = tree.layer_surface(content) == Some(surface) && layer_live(tree, content);
        if let Some(opening) = layers.opening.filter(|_| !live) {
            let attached = opening.surface != surface
                && within(tree, root, opening.surface)
                && within(tree, opening.surface, surface);
            layers.retired =
                requested && !attached && (layers.modal() || layers.trigger != trigger_identity);
            layers.opening = None;
        }
        if !requested || layers.auto_focus {
            layers.restore_popover_autofocus(tree);
            layers.autofocus_handled = false;
        }
        if !requested {
            layers.retired = false;
            layers.trigger = None;
            if was_requested || !draft_busy {
                layers.opening_seat = None;
            }
            if was_requested && layers.hover_kind() {
                layers.hover.automatic = false;
                layers.hover.unavailable_close = false;
                layers.hover.suppressed = layers.hover.interested();
                if !layers.close_delay.is_zero() {
                    layers.hover.clear_close_timing();
                }
            }
        } else if !layers.modal() && layers.trigger.is_some() && layers.trigger != trigger_identity
        {
            layers.retired = true;
        }
        if (requested
            || layers.truncation.is_some()
            || layers.hover.waiting_for_group
            || layers.trigger_wrapper)
            && !layers.retired
            && (layers.modal() || !layers.requires_trigger() || trigger.is_some())
        {
            self.anchored_overlays.insert(id);
        } else {
            self.anchored_overlays.remove(&id);
        }
        let available = !tree
            .semantic_flags(root)
            .intersects(Flags::HIDDEN | Flags::DISABLED)
            && (layers.modal()
                || trigger.is_none_or(|node| {
                    !tree
                        .semantic_flags(node)
                        .intersects(Flags::HIDDEN | Flags::DISABLED)
                }));
        if !available && layers.hover_kind() && layers.hover.automatic {
            layers.hover.lose_trigger();
        } else if available
            && requested
            && layers.hover.unavailable_close
            && layers.trigger.is_some()
            && layers.trigger == trigger_identity
            && !draft_busy
        {
            layers.hover.unavailable_close = false;
        }
        layers.anchor_hidden = requested
            && !layers.modal()
            && !layers.retired
            && trigger.is_some_and(|node| !anchor_visible(tree, surface, node));
        layers.requested_open = requested;
        for binding in &control.parts {
            match binding.owner.part {
                TRIGGER if layers.trigger_wrapper => {}
                TRIGGER if layers.kind != ControlKind::Tooltip => {
                    activation(tree, binding.node, FocusMode::All, ControlKeys::empty())
                }
                TRIGGER if tree.focus_mode(binding.node) == FocusMode::None => {
                    let _ = tree.node_mut(binding.node).and_then(|mut node| {
                        node.edit_style(|style| style.focus_mode = FocusMode::All)
                    });
                }
                CLOSE | AUTHORED_CLOSE => {
                    activation(tree, binding.node, FocusMode::All, ControlKeys::empty());
                }
                _ => {}
            }
        }
        layers.has_exit = layers.has_exit(tree, content, &control.parts, writable, public);
        // Placement can advance the layout revision without changing the trigger text.
        // Keep a live opening while waiting for a current text measurement.
        let permitted = layers
            .truncation_allows_presentation(tree, trigger)
            .unwrap_or(live);
        if !permitted {
            layers.hover.clear_dwell();
        }
        if requested
            && !blocked
            && layers.has_exit
            && available
            && !layers.hover.unavailable_close
            && permitted
            && !layers.retired
            && !layers.anchor_hidden
            && (layers.modal() || !layers.requires_trigger() || trigger.is_some())
        {
            layers.suppress_popover_autofocus(tree, content);
            if !live && layers.release.is_some() {
                let release = layers.release.take();
                if tree.pseudo_state(content).contains(P::EXITING) {
                    layers.recover_swipe(tree, release);
                }
            }
            let mut layer = layers.spec(tree, surface, content, trigger, safe);
            if layers.modal()
                && layers.delegate_open
                && bound
                && layers.has_exit_event(tree, content, &EventKind::Dismiss)
            {
                layer.dismiss_open_target = Some(root);
            }
            let same_kind = tree
                .surface_layers(surface)
                .find(|existing| existing.root == content)
                .is_some_and(|existing| existing.kind == layer.kind);
            if live && same_kind {
                let _ = tree.update_open_layer(surface, layer);
                layers.opening = LayerOpening::current(tree, content);
            } else {
                if live
                    || tree
                        .layer_surface(content)
                        .is_some_and(|previous| previous != surface)
                {
                    let _ = tree.close_layer(content);
                }
                if present_managed_layer(tree, surface, layer, layers.opening_seat).is_ok() {
                    layers.opening = LayerOpening::current(tree, content);
                    layers.trigger = trigger_identity;
                    if layers.hover_kind() {
                        layers.hover.clear_dwell();
                        layers.hover.patient_after = Some(now.saturating_add(PATIENT_CLICK));
                        layers.hover.warm = None;
                    }
                }
            }
        } else {
            let exiting = live && !requested && tree.retire_layer(content);
            if !exiting && (live || !tree.layers().is_layer_root(content)) {
                let _ = tree.park_layer(content);
            }
            layers.opening = None;
            cancel_swipe(tree, &mut layers.swipe);
            if !tree.pseudo_state(content).contains(P::EXITING) {
                layers.release = None;
            }
            layers.recovery = None;
        }
        let presented = layers.presented(tree);
        if !layers.requested_open && key.is_none() {
            layers.hover.warm_open = false;
        }
        if was_presented && !presented && layers.hover_kind() {
            if layers.close_delay.is_zero() {
                layers.hover.warm = Some(now.saturating_add(WARM_GRACE));
            } else {
                layers.hover.clear_close_timing();
            }
            layers.hover.patient_after = None;
        }
        let touch_target = handle.filter(|_| layers.swipe_enabled && presented);
        if layers.touch_target != touch_target {
            if let Some(node) = layers.touch_target {
                tree.set_touch_drag(node, false);
            }
            if let Some(node) = touch_target {
                tree.set_touch_drag(node, true);
            }
            layers.touch_target = touch_target;
        }
        if layers.recovery.is_some() {
            if self.timed.insert(tree, id, root) {
                tree.request_anim_frame(root);
            } else {
                layers.recovery = None;
            }
        } else {
            if !layers.close_delay.is_zero() {
                if draft_busy && layers.pending_close.get().is_some() {
                    layers.hover.clear_close_timing();
                }
                layers.reconcile_hover_close_deadline(tree, now, draft_busy);
            }
            layers.schedule_hover(&mut self.timed, tree, id, root, now, draft_busy);
        }
        if layers.modal() && presented && !live {
            self.validate_pending_layer_closes(tree, surface);
        }
        self.sync_wrapped_trigger(tree, id);
    }

    /// Reconciles overlay anchors after the surface's scroll or layout geometry changes.
    pub fn sync_overlay_layout(&mut self, tree: &mut UiTree, surface: NodeId) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        self.validate_pending_layer_closes(tree, surface);
        self.sync_overlay_anchors(tree, Some(surface));
    }

    pub(in crate::runtime) fn sync_overlay_anchors(
        &mut self,
        tree: &mut UiTree,
        surface: Option<NodeId>,
    ) {
        self.sync_layer_hover_interest(tree, surface, true);
        let changed: SmallVec<[ControlId; 4]> = self
            .anchored_overlays
            .iter()
            .filter_map(|&id| {
                let control = self.controls.get(id)?;
                let owner = match &control.behavior {
                    Behavior::Layers(layers) => layers.surface(tree, control.root),
                    _ => tree.interaction_root(control.root),
                };
                if surface.is_some_and(|surface| owner != surface) {
                    return None;
                }
                let Behavior::Layers(layers) = &control.behavior else {
                    return (self.detached_menu(tree, id) || self.detached_collection(tree, id))
                        .then_some(id);
                };
                let trigger = control
                    .part(TRIGGER)
                    .filter(|&node| tree.kind(node).is_some());
                let opening = layers
                    .content
                    .and_then(|node| LayerOpening::current(tree, node));
                let anchor_changed = layers.requested_open
                    && !layers.modal()
                    && (layers.trigger.is_some_and(|identity| {
                        Some(identity) != trigger.and_then(|node| tree.occupant_id(node))
                    }) || layers.anchor_hidden
                        != trigger.is_some_and(|node| !anchor_visible(tree, owner, node)));
                (opening != layers.opening
                    || opening.is_some_and(|opening| opening.surface != owner)
                    || layers.find_wrapped_trigger(tree, trigger) != layers.wrapped_trigger
                    || layers.modal_exit_changed(tree, control)
                    || layers.lost_swipe_capture(tree)
                    || anchor_changed)
                    .then_some(id)
            })
            .collect();
        for id in changed {
            self.project(tree, id);
        }
    }

    pub(in crate::runtime) fn anchor_has_open_popover(
        &self,
        tree: &UiTree,
        anchor: NodeId,
    ) -> bool {
        self.part_decorators(anchor).iter().copied().any(|id| {
            matches!(&self.controls[id].behavior, Behavior::Layers(layers)
                if layers.kind == ControlKind::Popover && layers.presented(tree))
        })
    }

    pub(in crate::runtime) fn sync_sibling_tooltips(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &self.controls[id];
        let Some(anchor) = control
            .decorator_anchor
            .filter(|_| control.spec.kind == ControlKind::Popover)
        else {
            return;
        };
        if !self.anchor_has_open_popover(tree, anchor) {
            return;
        }
        let tips: SmallVec<[_; 2]> = self
            .part_decorators(anchor)
            .iter()
            .copied()
            .filter(|&sibling| self.controls[sibling].spec.kind == ControlKind::Tooltip)
            .collect();
        for sibling in tips {
            let control = &mut self.controls[sibling];
            if let Behavior::Layers(layers) = &mut control.behavior {
                layers.hover.clear_dwell();
                layers.hover.suppressed = true;
                if !matches!(control.port, crate::ValuePort::TwoWay { .. }) {
                    control.value_state.accepted = UiValue::Bool(false);
                }
            }
            self.project(tree, sibling);
        }
    }

    pub(in crate::runtime) fn retire_layers(&mut self, tree: &mut UiTree, id: ControlId) {
        self.anchored_overlays.remove(&id);
        let mut wrapped_popup = None;
        if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
            let wrapped_trigger = layers.wrapped_trigger.take();
            if layers.kind != ControlKind::Tooltip {
                wrapped_popup = wrapped_trigger;
            }
            layers.restore_popover_autofocus(tree);
            if let Some(target) = layers.spring_target.take() {
                self.spring_loads.remove(&target);
                tree.set_spring_load(target, None);
            }
            cancel_swipe(tree, &mut layers.swipe);
            if let Some(node) = layers.touch_target {
                tree.set_touch_drag(node, false);
            }
            if let Some(content) = layers.content {
                tree.set_control_description_anchor(content, None);
                tree.unregister_layer(content);
            }
        }
        if let Some(target) = wrapped_popup {
            self.clear_wrapped_popup(tree, target);
        }
        self.timed.remove(&id);
    }
}

pub(super) fn layer_live(tree: &UiTree, node: NodeId) -> bool {
    tree.layer_open_generation(node).is_some()
}

fn anchor_visible(tree: &UiTree, surface: NodeId, anchor: NodeId) -> bool {
    if tree.interaction_root(anchor) != surface || !tree.is_available(anchor) {
        return false;
    }
    tree.local_bounds(anchor).is_none() || tree.overlay_anchor_bounds(surface, anchor).is_some()
}
