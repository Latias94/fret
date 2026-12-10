use fret_core::{
    ChangeReason, CoreEditProposal,
    behaviors::{Layer, LayerKind, Placement, PlacementSize},
};
use fret_data::{frame::SettlementOutcome, patch::EventRoute};

use crate::{
    DismissAttempt, pending_intent::PendingIntent, port::WriteRoute,
    runtime::layers::delegate_dismiss,
};

use super::*;

#[derive(Debug)]
pub(super) struct CollectionOpenRequest {
    pub(super) origin: PendingIntent<Option<CollectionOpenIntent>, TransactionId>,
    pub(super) open: bool,
    frame: u64,
    pub(super) root: OccupantId,
    pub(super) focus_revision: u64,
    pub(super) command_context: Option<Arc<fret_core::CommandContext>>,
    opening: Option<u64>,
    pub(super) applied: bool,
}

impl CollectionOpenRequest {
    pub(super) fn is_live(&self, tree: &UiTree, trigger: NodeId) -> bool {
        self.root.is_live_in(tree)
            && self.origin.target.node == trigger
            && self.origin.is_live(tree)
            && tree.interaction_root(trigger) == self.origin.surface.node
    }

    pub(super) fn focus_is_current(&self, tree: &UiTree) -> bool {
        self.focus_revision == tree.focus_revision_for_seat(self.origin.seat())
            && self
                .command_context
                .as_ref()
                .is_none_or(|context| context.is_valid_in(tree))
    }

    pub(super) fn typeahead_focus_is_current(&self, tree: &UiTree) -> bool {
        self.focus_is_current(tree) && tree.window_has_focus(self.origin.surface.node)
    }

    pub(super) fn has_typeahead(&self) -> bool {
        matches!(
            &self.origin.payload,
            Some(CollectionOpenIntent::Typeahead { .. })
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum CollectionFocusSettle {
    /// Edge-triggered blur during input dispatch: only closes when focus actually
    /// transitioned out of the collection branch during this event.
    Transition { before: Option<NodeId> },
    /// Programmatic focus settlement requested explicitly by the host.
    Programmatic,
}

impl Collection {
    pub(crate) fn is_controlled_open(&self) -> bool {
        self.authored_open.is_some()
    }

    pub(super) fn has_palette_exit(&self) -> bool {
        !self.palette()
            || self.embedded
            || !self.is_controlled_open()
            || self.open_route().is_some()
            || self.palette_dismiss
            || self.palette_close
    }

    fn open_route(&self) -> Option<WriteRoute> {
        self.open_port
            .as_ref()?
            .route_for(self.open_writer)
            .filter(|route| !matches!(route, WriteRoute::Local))
    }

    pub(super) fn palette_close_pending(&self, tree: &UiTree) -> bool {
        self.palette()
            && self.open_request.as_ref().is_some_and(|request| {
                !request.open
                    && request.is_live(tree, request.origin.target.node)
                    && request.opening
                        == self
                            .content
                            .and_then(|node| tree.layer_open_generation(node))
            })
    }

    /// Returns the requested state and whether its layer still presents in `tree`.
    pub fn open_state(&self, tree: &UiTree) -> OverlayOpenState {
        let mut open = self.open;
        open.set_presented(self.content.is_some_and(|content| {
            (self.embedded || tree.layer_surface(content).is_some())
                && !tree.pseudo_state(content).contains(P::EXITING)
        }));
        open
    }

    pub(super) fn layer_live(&self, tree: &UiTree) -> bool {
        self.content.is_some_and(|node| {
            tree.layer_surface(node).is_some() && !tree.pseudo_state(node).contains(P::EXITING)
        })
    }

    pub(super) fn contains_focus(
        &self,
        tree: &UiTree,
        control_root: NodeId,
        focus: NodeId,
    ) -> bool {
        if within(tree, focus, control_root) {
            return true;
        }
        let Some(content) = self.content else {
            return false;
        };
        let Some(mut layer_root) = tree
            .layers()
            .paint_order()
            .rev()
            .find(|layer| within(tree, focus, layer.root))
            .map(|layer| layer.root)
        else {
            return false;
        };
        while let Some(layer) = tree
            .layers()
            .paint_order()
            .find(|layer| layer.root == layer_root)
        {
            if layer.root == content {
                return true;
            }
            let Some(parent) = layer.parent_layer else {
                break;
            };
            layer_root = parent;
        }
        false
    }

    pub(super) fn popup(&self) -> bool {
        self.kind != ControlKind::Listbox
    }

    pub(super) fn defers_focus_close(&self, tree: &UiTree) -> bool {
        self.content.is_some_and(|content| {
            tree.has_pending_outside_press(content) || tree.has_pending_dismiss_attempt(content)
        })
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn begin_controlled_collection_exit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
    ) {
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        collection.authored_open = Some(false);
        collection.observed_open = Some(false);
        collection.close(tree, &mut self.owners);
        self.anchored_overlays.remove(&id);
    }

    pub(in crate::runtime) fn detached_collection(&self, tree: &UiTree, id: ControlId) -> bool {
        self.collection(id)
            .is_some_and(|collection| collection.open.presented && !collection.layer_live(tree))
    }

    pub(in crate::runtime) fn retire_collection(&mut self, tree: &mut UiTree, id: ControlId) {
        self.anchored_overlays.remove(&id);
        let Some(collection) = self.collection_mut(id) else {
            return;
        };
        collection.clear_select_press(tree);
        let rows: SmallVec<[NodeId; 32]> = collection.rows.iter().map(|row| row.node).collect();
        let external = collection.external;
        if collection.popup()
            && let Some(content) = collection.content
        {
            tree.unregister_layer(content);
        }
        for node in rows {
            tree.clear_logical_focus_item(node);
            tree.set_control_pointer_focus(node, None);
            if external {
                self.owners.remove(&node);
                if let Some(projector) = &self.projector {
                    projector.clear(tree, node);
                }
            }
        }
    }
}

impl BaseRuntime {
    /// Opens a popup on the given surface, capturing the focused command context for a palette.
    pub fn open_collection(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        self.sync_collection_if_live(tree, id);
        if self
            .collection(id)
            .is_some_and(|collection| collection.open.presented)
        {
            return self.collection(id).is_some_and(|collection| {
                collection.embedded
                    || collection
                        .content
                        .and_then(|content| tree.layer_surface(content))
                        == Some(surface)
            });
        }
        if self
            .collection(id)
            .is_some_and(|collection| collection.authored_open == Some(false))
        {
            return self.request_collection_open(
                tree,
                surface,
                id,
                seat,
                ChangeSource::Programmatic,
            );
        }
        if !self.collection(id).is_some_and(Collection::multi_combobox) {
            self.cancel(tree, id, false);
        }
        let context = self
            .collection(id)
            .filter(|collection| collection.palette())
            .and_then(|_| {
                tree.capture_command_context(surface, seat, None)
                    .map(Arc::new)
            });
        if !self.present_collection(tree, surface, id, seat, context) {
            return false;
        }
        if let Some(collection) = self.collection_mut(id) {
            collection.open_request = None;
        }
        self.project(tree, id);
        if let Some(index) = self.collection(id).and_then(Collection::active_index)
            && self.collection(id).is_some_and(|collection| {
                collection.external && collection.bound_node(tree, index).is_none()
            })
        {
            self.highlight(tree, surface, id, index, seat, true);
            if let Some(collection) = self.collection_mut(id) {
                collection.explicit_highlight = false;
            }
        }
        true
    }

    pub(super) fn request_collection_open(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        source: ChangeSource,
    ) -> bool {
        self.request_collection_open_with_intent(tree, surface, id, seat, source, None)
    }

    pub(super) fn request_collection_open_with_intent(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        source: ChangeSource,
        intent: Option<CollectionOpenIntent>,
    ) -> bool {
        if self
            .collection(id)
            .is_some_and(|collection| collection.authored_open == Some(false))
        {
            self.propose_collection_open(tree, id, (surface, seat, source), true, intent)
        } else {
            self.open_collection(tree, surface, id, seat)
        }
    }

    pub(super) fn present_collection(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        context: Option<Arc<fret_core::CommandContext>>,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(collection) = self.collection(id) else {
            return false;
        };
        let Some(content) = collection.content.filter(|_| collection.popup()) else {
            return false;
        };
        if collection.open.presented {
            return collection.embedded || tree.layer_surface(content) == Some(surface);
        }
        if !collection.has_palette_exit() {
            return false;
        }
        let palette = collection.palette();
        if !(tree.can_interact_for_seat(surface, seat, control.root, Interaction::Restore)
            || palette
                && !collection.embedded
                && tree.interaction_root(control.root) == surface
                && tree.is_available(control.root))
        {
            return false;
        }
        let embedded = collection.embedded;
        let owner = collection.editor_owner(control);
        let anchor = collection
            .parts
            .trigger
            .or(owner)
            .filter(|&node| !within(tree, node, content));
        let input = collection.parts.input;
        let captured = context.is_some();
        let embedded_context = embedded
            .then(|| {
                context.clone().or_else(|| {
                    tree.capture_command_context(surface, seat, None)
                        .map(Arc::new)
                })
            })
            .flatten();
        let layer = if palette {
            let Some(input) = input.filter(|&node| within(tree, node, content)) else {
                return false;
            };
            if !embedded && let Some(context) = context {
                tree.set_next_layer_command_context(content, context);
            }
            Layer::new(content, LayerKind::Modal).with(|layer| {
                layer.placement_target =
                    Some(PlacementTarget::ViewportTop(collection.placement_inset));
                layer.initial_focus = Some(input);
                layer.placement_size = PlacementSize::FIT_AVAILABLE_MAIN;
                layer.block_shortcuts = true;
                if let Some(color) = collection.scrim_color {
                    layer.scrim_color = color;
                }
                layer.backdrop_blur = collection.backdrop_blur;
            })
        } else {
            let Some(anchor) = anchor.filter(|&node| {
                tree.can_interact_for_seat(surface, seat, node, Interaction::Restore)
            }) else {
                return false;
            };
            Layer::new(content, LayerKind::Popover).with(|layer| {
                if collection.multi_combobox() {
                    // The chips belong to the opener even when they sit beside the input.
                    layer.anchor = Some(control.root);
                    layer.placement_target = Some(PlacementTarget::Anchor(anchor));
                } else {
                    layer.anchor = Some(anchor);
                }
                layer.placement = Some(Placement {
                    gap: collection.placement_gap,
                    ..Placement::default()
                });
                layer.placement_size =
                    PlacementSize::MATCH_ANCHOR_WIDTH | PlacementSize::FIT_AVAILABLE_MAIN;
                layer.hide_when_detached = true;
                layer.initial_focus = input.filter(|&node| within(tree, node, content));
            })
        }
        .with(|layer| {
            crate::overlay::apply_managed_layer_policy(
                layer,
                crate::overlay::OverlayDismissMode::SwallowOutsidePress,
            );
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
        });
        let control = &mut self.controls[id];
        let Behavior::Collection(collection) = &mut control.behavior else {
            return false;
        };
        if collection.exiting {
            collection.end_exit(tree, &mut self.owners);
        }
        collection.open.set_requested_open(true);
        collection.reveal_after_layout = true;
        collection.execution_frame = None;
        if embedded {
            tree.set_control_hidden(content, false);
            collection.open.set_presented(true);
        } else if collection.open.present(tree, surface, layer).is_err() {
            collection.open.set_requested_open(false);
            return false;
        } else {
            tree.set_control_hidden(content, false);
            if !palette {
                self.anchored_overlays.insert(id);
            }
        }
        collection.embedded_context = embedded_context;
        collection.opening_seat = if palette && !embedded && !captured {
            tree.focused_seats()
                .find(|(seat, focus)| {
                    *seat != SeatId::PRIMARY
                        && Some(*focus) == owner
                        && tree.layer_command_context(content, *seat).is_some()
                })
                .map_or(seat, |(seat, _)| seat)
        } else {
            seat
        };
        collection.sync_bound_query(tree);
        collection.sync_row_visibility(tree);
        collection.active = collection
            .selected_index(tree, &control.value_state.accepted)
            .or_else(|| collection.initial_active(tree));
        if collection.registered_palette() {
            collection.refresh_commands(tree);
            collection.fit_command_window(true);
            collection.sync_command_slots(tree);
            collection.index_rows();
        }
        if let Some(owner) = owner.filter(|&node| tree.focused_for_seat(seat) != Some(node)) {
            let _ = tree.set_focus_for_seat(surface, seat, owner);
        }
        true
    }

    fn sync_collection_if_live(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.collection(id).is_some() {
            self.sync_collection(tree, id);
        }
    }

    /// Resolves an outside press or Escape delivered through [`UiTree::drain_dismiss_attempts`].
    pub fn resolve_collection_dismissal(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        attempt: DismissAttempt,
        accept: bool,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(owner) = self
            .part_owner(attempt.root)
            .filter(|owner| owner.part == CONTENT)
        else {
            return false;
        };
        let Some(collection) = self
            .collection(owner.control)
            .filter(|collection| collection.content == Some(attempt.root))
        else {
            return false;
        };
        if !accept || !tree.is_current_dismiss_attempt(attempt) {
            return tree.resolve_dismiss_attempt(attempt, false);
        }
        if collection.is_controlled_open() {
            let palette = collection.palette();
            let origin = (attempt.surface, attempt.seat, attempt.source);
            let can_delegate =
                !palette || store.has_deliverable_event(tree, attempt.root, &EventKind::Dismiss);
            if palette && self.propose_collection_open(tree, owner.control, origin, false, None) {
                let _ = tree.resolve_dismiss_attempt(attempt, false);
                return true;
            }
            let delegated = if can_delegate {
                delegate_dismiss(
                    tree,
                    attempt.root,
                    attempt.seat,
                    attempt.source,
                    Some(attempt),
                )
            } else {
                let _ = tree.resolve_dismiss_attempt(attempt, false);
                false
            };
            let requested =
                !palette && self.propose_collection_open(tree, owner.control, origin, false, None);
            return delegated || requested;
        }
        let collection = self
            .collection_mut(owner.control)
            .expect("attached collection");
        if collection.open.resolve_dismissal(tree, attempt, true) {
            self.close_collection(tree, owner.control, attempt.source);
        } else {
            return false;
        }
        true
    }

    pub(in crate::runtime) fn collection_accepted(&mut self, tree: &mut UiTree, key: EditKey) {
        let Some(control) = self.controls.get_mut(key.control) else {
            return;
        };
        let collection = match &mut control.behavior {
            Behavior::Collection(collection) => collection,
            Behavior::TreeView(view) => {
                view.selection_accepted(key);
                return;
            }
            _ => return,
        };
        let cursor = collection
            .pending_cursor
            .take_if(|(pending, _)| *pending == key);
        let query_changed = collection.query_changed_since_submit(key);
        collection
            .submitted_query
            .take_if(|(pending, _)| *pending == key);
        let close = collection.popup()
            && collection.close_on_select
            && (!collection.multiple || cursor.is_some())
            && !query_changed
            && !collection.has_active_ime(tree);
        if let Some((_, cursor)) = cursor {
            collection.selection.set_cursor(key.seat, cursor);
        }
        if let Some((_, free_text)) = collection
            .pending_text
            .take_if(|(pending, _)| *pending == key)
        {
            if !query_changed {
                collection.querying = false;
                collection.editor_edited = false;
            }
            collection.free_text = free_text
                .filter(|text| control.value_state.accepted.as_str() == Some(text.as_str()));
        }
        collection.sync_selection(&control.value_state.accepted);
        if close {
            self.close_collection(
                tree,
                key.control,
                tree.active_input_device_for_seat(key.seat).source(),
            );
        }
    }

    pub(super) fn close_collection(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        source: ChangeSource,
    ) {
        if let Some(collection) = self.collection(id).filter(|collection| {
            collection.open.presented
                && (collection.embedded || collection.layer_live(tree))
                && collection.authored_open.is_some()
        }) {
            let seat = collection.opening_seat;
            let surface = tree.interaction_root(self.controls[id].root);
            let dismiss = collection.content.filter(|_| collection.palette_dismiss);
            if !self.propose_collection_open(tree, id, (surface, seat, source), false, None)
                && let Some(content) = dismiss
            {
                let _ = delegate_dismiss(tree, content, seat, source, None);
            }
            return;
        }
        self.retire_collection_presentation(tree, id);
        self.project(tree, id);
    }

    pub(super) fn retire_collection_presentation(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        let Behavior::Collection(collection) = &mut control.behavior else {
            return;
        };
        collection.close(tree, &mut self.owners);
        self.anchored_overlays.remove(&id);
        self.cancel(tree, id, false);
    }

    /// Settles collection popups after the host changes focus programmatically.
    pub fn settle_collection_focus(&mut self, tree: &mut UiTree, surface: NodeId, seat: SeatId) {
        if self.owner.is_some_and(|owner| owner.0 == tree.id()) {
            self.settle_collection_popups(
                tree,
                surface,
                seat,
                ChangeSource::Programmatic,
                CollectionFocusSettle::Programmatic,
            );
        }
    }

    pub(super) fn settle_collection_popups(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
        focus_settle: CollectionFocusSettle,
    ) {
        let focused = tree.focused_for_seat(seat);
        let closing: SmallVec<[ControlId; 2]> = tree
            .surface_layers(surface)
            .filter_map(|layer| {
                let owner = self.part_owner(layer.root)?;
                let collection = self.collection(owner.control)?;
                let root = self.controls[owner.control].root;
                let focus_left = !collection.palette()
                    && !collection.defers_focus_close(tree)
                    && focused.is_none_or(|focus| !collection.contains_focus(tree, root, focus))
                    && match focus_settle {
                        CollectionFocusSettle::Programmatic => true,
                        CollectionFocusSettle::Transition { before } => {
                            before != focused
                                && before
                                    .is_some_and(|node| collection.contains_focus(tree, root, node))
                        }
                    };
                (collection.open.presented
                    && collection.opening_seat == seat
                    && (!collection.layer_live(tree) || focus_left))
                    .then_some(owner.control)
            })
            .collect();
        for id in closing {
            self.close_collection(tree, id, source);
        }
    }

    fn propose_collection_open(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        (surface, seat, source): (NodeId, SeatId, ChangeSource),
        open: bool,
        intent: Option<CollectionOpenIntent>,
    ) -> bool {
        let frame = self.frame;
        let root = self.controls[id].root;
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        if collection.authored_open == Some(open) {
            return true;
        }
        let trigger = collection
            .parts
            .trigger
            .or(collection.parts.input)
            .unwrap_or(root);
        if !open && collection.palette_close_pending(tree) {
            return true;
        }
        if collection.open_request.as_ref().is_some_and(|request| {
            (request.frame == frame || open && collection.palette())
                && request.open == open
                && request.origin.seat() == seat
                && request.origin.is_on_surface(surface)
                && request.is_live(tree, trigger)
                && (!request.has_typeahead() || request.typeahead_focus_is_current(tree))
        }) {
            return true;
        }
        collection.open_request = None;
        let (Some(route), Some(root), Some(trigger), Some(surface)) = (
            collection.open_route(),
            tree.occupant_id(root),
            tree.occupant_id(trigger),
            tree.occupant_id(surface),
        ) else {
            return false;
        };
        let tx = TransactionId::allocate();
        let value = UiValue::Bool(open);
        let origin = tree.surface_origin(surface.node);
        let command_context = (open && collection.palette())
            .then(|| {
                tree.capture_command_context(surface.node, seat, None)
                    .map(Arc::new)
            })
            .flatten();
        let mut proposal = CoreEditProposal::absolute(
            tx,
            EditPhase::Commit,
            value.clone(),
            ChangeReason::TriggerToggle,
            seat,
            origin,
        )
        .with_occupant(trigger);
        proposal.writer = Some(collection.open_writer);
        let request = fret_core::input::AuthoredEventInput {
            source_kind: source,
            seat,
            surface: origin,
            tx,
            point: None,
            command_context: command_context.clone(),
            payload: Some(value),
        };
        let queued = match route {
            WriteRoute::LocalPath(path) => {
                let mut begin = proposal.clone();
                begin.phase = EditPhase::Begin;
                tree.queue_path_proposal(root, path, None, source, begin, false)
                    && tree.queue_path_proposal(root, path, None, source, proposal, true)
            }
            WriteRoute::HostPath(path) => {
                tree.queue_path_proposal(root, path, None, source, proposal, false)
            }
            WriteRoute::AuthoredRequest { event, generation } => EventRoute::Authored(generation)
                .dispatch_proposal(
                    tree,
                    root.node,
                    trigger.node,
                    &EventKind::named(event),
                    request,
                    proposal.with_occupant(root),
                ),
            _ => route.dispatch_request(tree, root.node, request),
        };
        if queued {
            collection.open_request = Some(CollectionOpenRequest {
                origin: PendingIntent::from_occupants(
                    tx,
                    surface,
                    trigger,
                    tree.seat_stamp(seat),
                    intent,
                ),
                open,
                frame,
                root,
                focus_revision: tree.focus_revision_for_seat(seat),
                command_context,
                opening: collection
                    .content
                    .and_then(|node| tree.layer_open_generation(node)),
                applied: false,
            });
        }
        queued
    }

    /// Delivers a terminal receipt for a controlled popup's `open` request.
    /// Apply receipts before projecting the corresponding authoritative `open` value.
    pub fn settle_collection_open_request(
        &mut self,
        tree: &UiTree,
        occupant: OccupantId,
        tx: TransactionId,
        outcome: SettlementOutcome,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(id) = self.control(occupant.node) else {
            return false;
        };
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let palette = collection.palette();
        let palette_close_pending = collection.palette_close_pending(tree);
        let Some(request) = collection
            .open_request
            .as_mut()
            .filter(|request| request.origin.matches_key(&tx) && request.root == occupant)
        else {
            return false;
        };
        if matches!(outcome, SettlementOutcome::Applied { .. })
            && (request.open && (palette || request.is_live(tree, request.origin.target.node))
                || palette_close_pending)
        {
            request.applied = true;
        } else {
            if palette_close_pending {
                collection.execution_frame = None;
            }
            collection.open_request = None;
        }
        true
    }
}

impl Collection {
    pub(super) fn end_exit(
        &mut self,
        tree: &mut UiTree,
        owners: &mut FxHashMap<NodeId, PartOwner>,
    ) {
        self.exiting = false;
        if self.kind == ControlKind::Autocomplete && self.querying {
            self.filter_query = SmolStr::default();
            self.visible = None;
            self.positions.clear();
        } else {
            self.reset_search();
        }
        self.query_read_pending = self.bound_query.is_some();
        if let Some(items) = self.deferred_items.take() {
            if self.external {
                self.replace_external_items(tree, items, self.parts.trigger, owners);
            } else {
                let previous = self.replace_items(items);
                self.items_replaced(tree, &previous);
            }
        }
    }

    pub(super) fn close(&mut self, tree: &mut UiTree, owners: &mut FxHashMap<NodeId, PartOwner>) {
        self.clear_select_press(tree);
        if let Some(content) = self.content {
            if self.embedded {
                tree.set_control_hidden(content, true);
            } else {
                let _ = tree.retire_layer(content);
            }
            self.exiting = tree.pseudo_state(content).contains(P::EXITING);
        }
        self.open.set_requested_open(false);
        self.reveal_after_layout = false;
        self.execution_frame = None;
        self.open_request = None;
        self.clear_focus();
        self.pending_cursor = None;
        self.pending_text = None;
        self.embedded_context = None;
        if !self.exiting {
            self.end_exit(tree, owners);
        }
    }
}
