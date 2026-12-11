use fret_core::EditPhase;

use crate::{DismissAttempt, EditKey, EditProposal, pending_intent::PendingIntent};

use super::*;

#[derive(Debug)]
pub(super) struct PendingClosePayload {
    dismissal: DismissalStamp,
    pub(super) attempt: Option<DismissAttempt>,
    pub(super) previous_source: ChangeSource,
    pub(super) previous_reason: ChangeReason,
}

impl PendingIntent<PendingClosePayload> {
    pub(super) fn invalidation(
        &self,
        tree: &UiTree,
        surface: NodeId,
        content: Option<NodeId>,
    ) -> Option<DismissalInvalidation> {
        if content != Some(self.target.node) || !self.is_on_surface(surface) || !self.is_live(tree)
        {
            return Some(DismissalInvalidation::Stale);
        }
        self.payload
            .dismissal
            .invalidation(tree, surface, self.target.node, self.payload.attempt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DismissalInvalidation {
    Stale,
    Blocked,
}

impl Layers {
    pub(super) fn modal(&self) -> bool {
        match self.kind {
            ControlKind::Dialog => self.modal,
            ControlKind::AlertDialog | ControlKind::Sheet | ControlKind::Drawer => true,
            _ => false,
        }
    }

    pub(super) fn requires_trigger(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Popover | ControlKind::Tooltip | ControlKind::HoverCard
        )
    }

    pub(super) fn suppress_popover_autofocus(&mut self, tree: &mut UiTree, content: NodeId) {
        if self.autofocus_handled || self.kind != ControlKind::Popover || self.auto_focus {
            return;
        }
        // Core checks authored autofocus on layer open and again after bindings settle.
        let mut pending = smallvec::SmallVec::<[NodeId; 8]>::from_slice(&[content]);
        while let Some(node) = pending.pop() {
            if tree.style(node).is_some_and(|style| style.autofocus)
                && let Some(occupant) = tree.occupant_id(node)
            {
                let _ = tree
                    .node_mut(node)
                    .and_then(|mut node| node.edit_style(|style| style.autofocus = false));
                self.autofocus_nodes.push(occupant);
            }
            pending.extend(
                tree.children(node)
                    .iter()
                    .copied()
                    .filter(|&child| !tree.layers().is_layer_root(child)),
            );
        }
        self.autofocus_handled = true;
    }

    pub(super) fn restore_popover_autofocus(&mut self, tree: &mut UiTree) {
        for occupant in self.autofocus_nodes.drain(..) {
            if occupant.is_live_in(tree) {
                let _ = tree
                    .node_mut(occupant.node)
                    .and_then(|mut node| node.edit_style(|style| style.autofocus = true));
            }
        }
    }

    pub(super) fn alert(&self, tree: &UiTree, content: NodeId) -> bool {
        self.kind == ControlKind::AlertDialog
            || self.kind == ControlKind::Dialog
                && tree
                    .authored_semantics(content)
                    .is_some_and(|node| node.role == Role::AlertDialog)
    }

    pub(super) fn dismisses_on_backdrop(&self, alert: bool) -> bool {
        if alert {
            self.allow_alert_backdrop
        } else {
            self.dismiss_backdrop
        }
    }

    pub(super) fn has_exit_event(&self, tree: &UiTree, node: NodeId, event: &EventKind) -> bool {
        tree.authored_handler(node, event).map_or_else(
            || tree.has_node_event(node, event),
            |handler| self.exit_handlers.contains(&(node, handler)),
        )
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn spring_open_layer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        spring: fret_core::SpringLoadEvent,
    ) {
        let Behavior::Layers(layers) = &self.controls[id].behavior else {
            return;
        };
        if layers.requested_open
            || layers.delegate_open
            || layers.pending_close.is_some()
            || self.controls[id].edit_key().is_some()
        {
            return;
        }
        let _ = self.activate_layers(
            tree,
            store,
            spring.surface,
            id,
            spring.target.node,
            spring.drag_id.seat,
            ChangeSource::Programmatic,
        );
    }

    pub(super) fn cancel_layer_close(&mut self, tree: &mut UiTree, id: ControlId, blocked: bool) {
        let control = &mut self.controls[id];
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        let Some(pending) = layers.pending_close.take() else {
            return;
        };
        if let Some(attempt) = pending.payload.attempt {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
        let release = layers.release.take();
        layers.recover_swipe(tree, release);
        if control
            .edit_key()
            .is_some_and(|key| pending.matches_key(&key))
        {
            self.cancel(tree, id, false);
            if blocked {
                self.controls[id].issue =
                    Some(crate::WriteIssue::Rejected(crate::WriteRejection {
                        code: "layer-blocked".into(),
                        message: "Another modal owns dismissal".into(),
                    }));
            }
        }
    }

    pub(super) fn validate_pending_layer_closes(&mut self, tree: &mut UiTree, surface: NodeId) {
        let cancelled: SmallVec<[(ControlId, bool); 4]> = self
            .active_edits
            .iter()
            .filter_map(|&id| {
                let control = self.controls.get(id)?;
                if !control.waiting_for_receipt() {
                    return None;
                }
                let key = control.draft.as_ref()?.key;
                let Behavior::Layers(layers) = &control.behavior else {
                    return None;
                };
                let pending = layers.pending_close.get()?;
                if !pending.matches_key(&key) || layers.surface(tree, control.root) != surface {
                    return None;
                }
                let invalidation = pending.invalidation(tree, surface, control.part(CONTENT))?;
                Some((id, invalidation == DismissalInvalidation::Blocked))
            })
            .collect();
        for (id, blocked) in cancelled {
            self.cancel_layer_close(tree, id, blocked);
            self.project(tree, id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn activate_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let Behavior::Layers(layers) = &mut control.behavior else {
            return None;
        };
        if !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate) {
            return None;
        }
        let part = if control.decorator_anchor == Some(target) {
            TRIGGER
        } else {
            self.owners.get(&target)?.part
        };
        let open = match part {
            TRIGGER => {
                if layers.kind == ControlKind::Tooltip
                    || layers.delegate_open && !layers.requested_open
                {
                    return None;
                }
                let pointer = matches!(
                    source,
                    ChangeSource::Mouse | ChangeSource::Pen | ChangeSource::Ray3D
                );
                if layers.hover_kind()
                    && pointer
                    && (!layers.presented(tree)
                        || layers
                            .hover
                            .patient_after
                            .is_some_and(|deadline| deadline > self.timed.now(tree)))
                {
                    if !layers.requested_open {
                        layers.hover.suppressed = true;
                        layers.hover.clear_dwell();
                    }
                    return None;
                }
                !layers.requested_open
            }
            SAFE_ACTION | CLOSE if layers.presented(tree) && !layers.delegate_close => false,
            _ => return None,
        };
        if layers.hover_kind() && open {
            layers.hover.suppressed = false;
            layers.hover.automatic = false;
        }
        let reason = ChangeReason::TriggerToggle;
        if !open {
            let intent = DismissIntent::new(
                tree,
                EditOrigin {
                    target: layers.content?,
                    surface,
                    seat,
                    source,
                },
                reason,
            )?;
            return self
                .request_layer_close(tree, store, id, target, intent)
                .edit();
        }
        self.write_layer(
            tree,
            store,
            LayerWrite {
                id,
                target,
                surface,
                seat,
                source,
                open,
                allow_unavailable: false,
                dismiss: None,
                reason,
            },
        )
    }

    pub(in crate::runtime) fn dismiss_layers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        attempt: DismissAttempt,
    ) -> bool {
        let Some(control) = self.controls.get(id) else {
            return false;
        };
        let Behavior::Layers(layers) = &control.behavior else {
            return false;
        };
        if layers.content != Some(attempt.root) {
            return false;
        }
        if let Some(intent) = DismissIntent::from_attempt(tree, attempt) {
            self.request_layer_close(tree, store, id, attempt.root, intent);
        } else {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
        true
    }

    pub(super) fn request_layer_close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        target: NodeId,
        intent: DismissIntent,
    ) -> LayerDismiss {
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return LayerDismiss::Rejected;
        };
        let content = intent.content.node;
        let surface = intent.surface.node;
        if !intent.is_current(tree)
            || !layers.presented(tree)
            || layers.content != Some(content)
            || intent.attempt.is_none()
                && !tree.can_interact_for_seat(surface, intent.seat, target, Interaction::Activate)
            || control.port.is_secret(store)
        {
            intent.reject(tree);
            return LayerDismiss::Rejected;
        }
        if layers.delegate_dismiss || can_delegate_dismiss(control, store, tree, content) {
            if !intent.delegate(tree, store) {
                return LayerDismiss::Rejected;
            }
            if let Behavior::Layers(layers) = &mut self.controls[id].behavior
                && !layers.close_delay.is_zero()
            {
                layers.hover.clear_close_timing();
                layers.hover.close_attempted = true;
                self.project(tree, id);
            }
            return LayerDismiss::Delegated;
        }
        let write = LayerWrite {
            id,
            target,
            surface,
            seat: intent.seat,
            source: intent.source,
            open: false,
            allow_unavailable: false,
            dismiss: Some(intent),
            reason: intent.reason,
        };
        if let Some(key) = self.write_layer(tree, store, write) {
            LayerDismiss::Proposed(key)
        } else {
            intent.reject(tree);
            LayerDismiss::Rejected
        }
    }

    pub(super) fn write_layer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        request: LayerWrite,
    ) -> Option<EditKey> {
        let control = self.controls.get(request.id)?;
        if !control.writable()
            || control.port.is_secret(store)
            || tree.semantic_flags(control.root).contains(Flags::READ_ONLY)
            || !request.allow_unavailable
                && tree
                    .semantic_flags(control.root)
                    .intersects(Flags::HIDDEN | Flags::DISABLED)
            || matches!(&control.behavior, Behavior::Layers(layers) if layers.requested_open == request.open)
            || control
                .draft_phase()
                .is_some_and(|phase| phase != crate::DraftPhase::Editing)
        {
            return None;
        }
        let key = self.begin_edit(
            tree,
            request.id,
            crate::EditOrigin {
                target: request.target,
                surface: request.surface,
                seat: request.seat,
                source: request.source,
            },
            request.reason,
        )?;
        self.preview_edit(
            tree,
            request.id,
            EditProposal::absolute(
                UiValue::Bool(request.open),
                EditPhase::Commit,
                request.reason,
            ),
        )?;
        let control = &mut self.controls[request.id];
        let previous_source = control.source;
        let previous_reason = control.reason;
        let mut previous_opening_seat = None;
        if let Behavior::Layers(layers) = &mut control.behavior {
            if request.open {
                previous_opening_seat = layers.opening_seat.replace(tree.seat_stamp(request.seat));
            }
            layers.pending_close.set(request.dismiss.map(|intent| {
                PendingIntent::from_occupants(
                    key,
                    intent.surface,
                    intent.content,
                    tree.seat_stamp(intent.seat),
                    PendingClosePayload {
                        dismissal: intent.dismissal,
                        attempt: intent.attempt,
                        previous_source,
                        previous_reason,
                    },
                )
            }));
        }
        let submitted = self.submit(tree, store, request.id);
        if submitted.is_none() {
            if request.open
                && let Behavior::Layers(layers) = &mut self.controls[request.id].behavior
            {
                layers.opening_seat = previous_opening_seat;
            }
            self.cancel_layer_close(tree, request.id, false);
            if self.controls[request.id].edit_key() == Some(key) {
                self.cancel_edit(tree, request.id, false, request.reason);
            }
        }
        submitted
    }
}

pub(in crate::runtime) fn can_delegate_dismiss(
    control: &ControlState,
    store: &DataStore,
    tree: &UiTree,
    content: NodeId,
) -> bool {
    !control.writable()
        && !control.port.is_secret(store)
        && has_deliverable_dismiss(tree, store, content)
}

fn has_deliverable_dismiss(tree: &UiTree, store: &DataStore, content: NodeId) -> bool {
    if tree
        .authored_handler(content, &EventKind::Dismiss)
        .is_some()
    {
        store.has_deliverable_event(tree, content, &EventKind::Dismiss)
    } else {
        tree.has_node_event(content, &EventKind::Dismiss)
    }
}

fn dismiss_change_reason(reason: DismissReason) -> ChangeReason {
    match reason {
        DismissReason::Backdrop | DismissReason::PointerDownOutside => ChangeReason::OutsidePress,
        DismissReason::Escape => ChangeReason::Escape,
        DismissReason::Blur | DismissReason::FocusOutside => ChangeReason::Blur,
        DismissReason::Wheel => ChangeReason::Wheel,
    }
}

/// A close request tied to one live presentation, including programmatic gestures.
#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct DismissIntent {
    content: OccupantId,
    surface: OccupantId,
    dismissal: DismissalStamp,
    pub(in crate::runtime) seat: SeatId,
    pub(in crate::runtime) source: ChangeSource,
    pub(in crate::runtime) reason: ChangeReason,
    pub(in crate::runtime) attempt: Option<DismissAttempt>,
}

#[derive(Debug, Clone, Copy)]
struct DismissalStamp {
    generation: u64,
    revision: u64,
}

impl DismissalStamp {
    fn invalidation(
        self,
        tree: &UiTree,
        surface: NodeId,
        content: NodeId,
        attempt: Option<DismissAttempt>,
    ) -> Option<DismissalInvalidation> {
        if tree.layer_surface(content) != Some(surface)
            || tree.layer_open_generation(content) != Some(self.generation)
        {
            return Some(DismissalInvalidation::Stale);
        }
        if tree.layer_dismissal_blocked(surface, content)
            || tree.layer_dismissal_revision(content) != Some(self.revision)
        {
            return Some(DismissalInvalidation::Blocked);
        }
        attempt
            .filter(|&attempt| !tree.is_current_dismiss_attempt(attempt))
            .map(|_| DismissalInvalidation::Stale)
    }
}

impl DismissIntent {
    pub(in crate::runtime) fn new(
        tree: &UiTree,
        origin: EditOrigin,
        reason: ChangeReason,
    ) -> Option<Self> {
        let intent = Self {
            content: tree.occupant_id(origin.target)?,
            surface: tree.occupant_id(origin.surface)?,
            dismissal: DismissalStamp {
                generation: tree.layer_open_generation(origin.target)?,
                revision: tree.layer_dismissal_revision(origin.target)?,
            },
            seat: origin.seat,
            source: origin.source,
            reason,
            attempt: None,
        };
        intent.is_current(tree).then_some(intent)
    }

    pub(in crate::runtime) fn from_attempt(tree: &UiTree, attempt: DismissAttempt) -> Option<Self> {
        let mut intent = Self::new(
            tree,
            EditOrigin {
                target: attempt.root,
                surface: attempt.surface,
                seat: attempt.seat,
                source: attempt.source,
            },
            dismiss_change_reason(attempt.reason),
        )?;
        intent.attempt = Some(attempt);
        intent.is_current(tree).then_some(intent)
    }

    fn invalidation(self, tree: &UiTree) -> Option<DismissalInvalidation> {
        if !self.occupants_live(tree) {
            return Some(DismissalInvalidation::Stale);
        }
        self.dismissal
            .invalidation(tree, self.surface.node, self.content.node, self.attempt)
    }

    pub(in crate::runtime) fn is_current(self, tree: &UiTree) -> bool {
        self.invalidation(tree).is_none()
    }

    pub(in crate::runtime) fn occupants_live(self, tree: &UiTree) -> bool {
        self.content.is_live_in(tree) && self.surface.is_live_in(tree)
    }

    pub(in crate::runtime) fn reject(self, tree: &mut UiTree) {
        if let Some(attempt) = self.attempt {
            let _ = tree.resolve_dismiss_attempt(attempt, false);
        }
    }

    pub(in crate::runtime) fn delegate(self, tree: &mut UiTree, store: &DataStore) -> bool {
        let deliver =
            self.is_current(tree) && has_deliverable_dismiss(tree, store, self.content.node);
        self.reject(tree);
        deliver && delegate_dismiss(tree, self.content.node, self.seat, self.source, None)
    }
}

pub(in crate::runtime) fn delegate_dismiss(
    tree: &mut UiTree,
    content: NodeId,
    seat: SeatId,
    source: ChangeSource,
    attempt: Option<DismissAttempt>,
) -> bool {
    // The authored handler can request a close while the current opening stays live.
    if attempt.is_some_and(|attempt| !tree.resolve_dismiss_attempt(attempt, false)) {
        return false;
    }
    tree.trigger_for_seat(content, &EventKind::Dismiss, source, seat)
}

pub(in crate::runtime) fn interactive_modal_close(
    tree: &UiTree,
    node: NodeId,
    content: NodeId,
) -> bool {
    tree.eligibility(node).is_focus_eligible()
        && std::iter::successors(Some(node), |&node| tree.parent(node)).find(|&node| {
            node == content
                || !tree.eligibility(node).is_a11y_projected()
                || tree.pseudo_state(node).intersects(P::DISABLED | P::EXITING)
        }) == Some(content)
}

pub(super) fn top_modal(tree: &UiTree, surface: NodeId, target: NodeId) -> Option<NodeId> {
    tree.active_modal_for(surface, target)
        .map(|layer| layer.root)
}

pub(super) struct LayerWrite {
    pub(super) id: ControlId,
    pub(super) target: NodeId,
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    pub(super) source: ChangeSource,
    pub(super) open: bool,
    pub(super) allow_unavailable: bool,
    pub(super) dismiss: Option<DismissIntent>,
    pub(super) reason: fret_core::ChangeReason,
}

#[derive(Clone, Copy)]
pub(super) enum LayerDismiss {
    Rejected,
    Delegated,
    Proposed(EditKey),
}

impl LayerDismiss {
    fn edit(self) -> Option<EditKey> {
        match self {
            Self::Proposed(key) => Some(key),
            _ => None,
        }
    }
}
