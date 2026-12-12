use std::time::Duration;

use fret_core::{
    ChangeReason, ChangeSource, EditPhase, InputEvent, InputRoutePolicy, NavDirection, NodeId,
    PointerId, ScrollPhase, SeatId, SequencePhase, TransactionId, UiTree, WakeReason,
    behaviors::{DismissReason, Interaction},
    input::{
        ArenaCandidateId, CandidateState, DispatchOptions, DragAxis, EventKind,
        GestureAdmissionError, GestureEvents, GestureId, GestureSpec, HitFilter, InputDeviceId,
        InputOrigin, InputResponse, InputRoutingVerdict, InputSample, KeyCode, Modifiers,
        OwnerStamp, PointerButton, PointerCapture, PointerDispatchOptions, PointerLockCursor,
        PointerSequenceKey, arena::PointerSequence,
    },
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags},
};
use fret_data::{DataStore, UiValue, WriterAuthority};
use fret_render::Rect;
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;

use super::{BaseRuntime, PointerContact, form::PinPasteSnapshot};
use crate::{
    ControlId, ControlKind, DraftPhase, EditKey, EditOrigin, EditProposal, EffectOp, ValuePort,
    WriteIssue, WriteRejection,
    controls::{
        Behavior,
        drag_number::{self, INVALID_NUMBER, committed_text},
        pointer_lease::PointerLease,
        tabs,
    },
    registry::{CLOSE, DECREASE, HANDLE, INCREASE, INPUT},
};

/// One host-supplied operation on a control in a presenting surface.
#[derive(Debug)]
pub struct ControlInput {
    /// Node receiving the operation, such as a control root or authored part.
    pub target: NodeId,
    /// Source to attribute to any resulting value change.
    pub source: ChangeSource,
    /// Seat supplying the operation and owning any resulting edit.
    pub seat: SeatId,
    /// Operation to route to the target's controller.
    pub event: ControlEvent,
}

/// Host-neutral operations for a routed control, including synthetic or accessibility input.
#[derive(Debug)]
pub enum ControlEvent {
    /// Invoke the target's activation behavior.
    Activate,
    /// Start an edit from the current accepted value.
    Begin,
    /// Stage a proposed value in a draft without submitting it.
    Preview(UiValue),
    /// Submit a value for settlement, beginning an edit if necessary.
    Commit(UiValue),
    /// Cancel the active edit belonging to this seat.
    Cancel,
}

/// Result of routing an accessibility action through the controller runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SemanticDispatch {
    /// Whether the controller handled the action, even when it produced no edit.
    pub handled: bool,
    /// Edit associated with the action, if one was created or updated.
    pub edit_key: Option<EditKey>,
    /// Whether activation was consumed and should stop propagating.
    pub consumed_activate: bool,
}

#[derive(Debug)]
pub(super) struct ScrubGroup {
    name: SmolStr,
    parent: NodeId,
    last: [f32; 2],
    members: SmallVec<[ControlId; 4]>,
}

const NUMBER_REPEAT_DELAY: Duration = Duration::from_millis(400);
const NUMBER_REPEAT_INTERVAL: Duration = Duration::from_millis(60);

#[derive(Debug, Clone, Copy)]
pub(super) struct NumberStepHold {
    lease: PointerLease,
    deadline: Duration,
}

impl SemanticDispatch {
    fn from_edit(edit_key: Option<EditKey>) -> Self {
        Self {
            handled: edit_key.is_some(),
            edit_key,
            consumed_activate: false,
        }
    }
}

pub(crate) enum NumberTextOutcome {
    Edited,
    Committed,
    AwaitingReceipt,
    Rejected,
    Cancelled,
}

/// State Base needs from immediately before a host dispatches an input event.
#[derive(Debug, Clone, Copy)]
pub struct ControlInputSnapshot {
    seat: SeatId,
    focus: Option<NodeId>,
    pin_paste: Option<PinPasteSnapshot>,
    composing: bool,
    ime_commit: bool,
    capture: Option<PointerCapture>,
    capture_token: Option<TransactionId>,
    gesture: Option<GestureId>,
    action_start: usize,
    physical_pointer: bool,
    pointer_device: InputDeviceId,
}

pub(super) struct RoutedInput<'a> {
    pub tree: &'a mut UiTree,
    pub store: &'a mut DataStore,
    pub surface: NodeId,
    pub event: &'a InputEvent,
    pub seat: SeatId,
    pub before: Option<NodeId>,
    pub target: Option<NodeId>,
    pub composing: bool,
    pub ime_commit: bool,
    pub confirmed_field_edit: bool,
    pub capture_before: Option<PointerCapture>,
    pub capture_token_before: Option<TransactionId>,
    pub gesture_before: Option<GestureId>,
    pub hit_filter: Option<&'a HitFilter<'a>>,
    pub defer_dismissals: bool,
    pub physical_pointer: bool,
    pub pointer_device: InputDeviceId,
    pub cleanup_only: bool,
}

impl RoutedInput<'_> {
    pub fn key(&self) -> Option<KeyCode> {
        match self.event {
            InputEvent::KeyDown { stroke, .. } => Some(stroke.key.clone()),
            InputEvent::Navigate { direction, .. } => Some(KeyCode::Arrow(*direction)),
            _ => None,
        }
    }

    pub fn source(&self) -> ChangeSource {
        input_source(self.tree, self.seat, self.event)
    }

    pub fn pointer_contact(&self) -> Option<PointerContact> {
        Some((self.pointer_device, self.event.pointer_id()?))
    }
}

fn input_source(tree: &UiTree, seat: SeatId, event: &InputEvent) -> ChangeSource {
    match event {
        InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. } => ChangeSource::Keyboard,
        _ => event.pointer_id().map_or_else(
            || tree.active_input_device_for_seat(seat).source(),
            PointerId::source,
        ),
    }
}

#[derive(Debug, Default)]
pub(super) struct SeatScopes {
    boundaries: rustc_hash::FxHashSet<NodeId>,
    claims: rustc_hash::FxHashMap<SeatId, (fret_core::OccupantId, fret_core::SeatStamp)>,
}

impl BaseRuntime {
    pub(super) fn retire_seat_scopes(
        &mut self,
        tree: &mut UiTree,
        instance: fret_data::patch::InstanceId,
    ) {
        self.seat_scopes.remove(&instance);
        self.arbitrate_seat_scopes(tree);
    }

    pub(super) fn sync_seat_scopes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: super::ControlMount<'_>,
        delta: &fret_data::patch::MountDelta,
    ) {
        let instance = mount.root_instance();
        let root = mount.root();
        if root == NodeId::default() {
            self.seat_scopes.remove(&instance);
        } else {
            let mut changed = !delta.removed.is_empty()
                || !delta.spawned.is_empty()
                || !delta.props_changed.is_empty()
                || !delta.sessions_reset.is_empty();
            if let Some(scopes) = self.seat_scopes.get_mut(&instance) {
                for node in &delta.removed {
                    scopes.boundaries.remove(node);
                }
            }
            for node in std::iter::once(root).chain(
                delta
                    .spawned
                    .iter()
                    .chain(&delta.props_changed)
                    .chain(&delta.sessions_reset)
                    .copied(),
            ) {
                let role = mount.input_seat_role(node);
                let inherited = tree
                    .parent(node)
                    .and_then(|parent| mount.input_seat_role(parent));
                if role.is_some() && (node == root || role != inherited) {
                    changed |= self
                        .seat_scopes
                        .entry(instance)
                        .or_default()
                        .boundaries
                        .insert(node);
                } else if let Some(scopes) = self.seat_scopes.get_mut(&instance) {
                    changed |= scopes.boundaries.remove(&node);
                }
            }
            if let Some(scopes) = self.seat_scopes.get_mut(&instance) {
                scopes.claims.clear();
                for &node in &scopes.boundaries {
                    let Some(seat) = mount.input_scope_seat(tree, store, node) else {
                        continue;
                    };
                    let Some(occupant) = tree.occupant_id(node) else {
                        continue;
                    };
                    let claim = scopes
                        .claims
                        .entry(seat)
                        .or_insert((occupant, tree.seat_stamp(seat)));
                    if (node != root, node) < (claim.0.node != root, claim.0.node) {
                        claim.0 = occupant;
                    }
                }
                if scopes.boundaries.is_empty() {
                    self.seat_scopes.remove(&instance);
                }
            }
            if !changed
                && self.owned_seat_scopes.iter().all(|(&seat, &occupant)| {
                    occupant.is_live_in(tree)
                        && tree.interaction_mount_live(occupant.node)
                        && tree.seat_default_scope(seat) == Some(occupant.node)
                })
                && self.seat_scopes.values().all(|scopes| {
                    scopes.claims.iter().all(|(&seat, &(occupant, stamp))| {
                        !tree.is_seat_stamp_live(stamp)
                            || !occupant.is_live_in(tree)
                            || !tree.interaction_mount_live(occupant.node)
                            || self.owned_seat_scopes.contains_key(&seat)
                    })
                })
            {
                return;
            }
        }
        self.arbitrate_seat_scopes(tree);
    }

    fn arbitrate_seat_scopes(&mut self, tree: &mut UiTree) {
        if self.seat_scopes.is_empty() && self.owned_seat_scopes.is_empty() {
            return;
        }
        let mut candidates = std::mem::take(&mut self.seat_scope_candidates);
        candidates.clear();
        for scopes in self.seat_scopes.values() {
            for (&seat, &(occupant, stamp)) in &scopes.claims {
                if tree.is_seat_stamp_live(stamp)
                    && occupant.is_live_in(tree)
                    && tree.interaction_mount_live(occupant.node)
                {
                    let candidate = candidates.entry(seat).or_insert(occupant);
                    if self.owned_seat_scopes.get(&seat) == Some(&occupant)
                        || self.owned_seat_scopes.get(&seat) != Some(candidate)
                            && occupant.node < candidate.node
                    {
                        *candidate = occupant;
                    }
                }
            }
        }
        self.owned_seat_scopes.retain(|seat, occupant| {
            if candidates.get(seat) == Some(occupant)
                && tree.seat_default_scope(*seat) == Some(occupant.node)
            {
                return true;
            }
            if tree.seat_default_scope(*seat) == Some(occupant.node) {
                tree.set_seat_default_scope(*seat, None);
            }
            false
        });
        for (seat, occupant) in candidates.drain() {
            if tree.seat_default_scope(seat).is_none()
                && tree.set_seat_default_scope(seat, Some(occupant.node))
            {
                self.owned_seat_scopes.insert(seat, occupant);
            }
        }
        self.seat_scope_candidates = candidates;
    }

    /// Registers a control root or bound part during collection or while routing PointerDown.
    pub fn register_control_gesture(
        &self,
        tree: &mut UiTree,
        gesture: GestureId,
        control: ControlId,
        target: NodeId,
        spec: GestureSpec,
        immediate: bool,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let state = self
            .state(control)
            .ok_or(GestureAdmissionError::Unavailable)?;
        if self.owner.is_none_or(|(owner, _)| owner != tree.id())
            || !(state.root == target
                || self
                    .part_owner(target)
                    .is_some_and(|owner| owner.control == control)
                || state.decorator_anchor == Some(target))
        {
            return Err(GestureAdmissionError::Unavailable);
        }
        let occupant = tree
            .occupant_epoch(target)
            .ok_or(GestureAdmissionError::Unavailable)?;
        tree.register_control_gesture_candidate(
            gesture,
            OwnerStamp {
                node: target,
                occupant,
                registration_gen: state.generation,
            },
            spec,
            immediate,
        )
    }

    /// Advances the shared arena once for a physical move and returns its ordered deliveries.
    pub fn advance_control_gestures(
        &self,
        tree: &mut UiTree,
        sequence: PointerSequenceKey,
        point: [f32; 2],
        time_ns: u64,
    ) -> GestureEvents {
        if self.owner.is_some_and(|(owner, _)| owner == tree.id()) {
            tree.advance_pointer_sequence(sequence, point, time_ns)
        } else {
            GestureEvents::new()
        }
    }

    /// Snapshots focus, capture, and editor state before dispatching real input on the default device.
    pub fn capture_input(&self, tree: &UiTree, event: &InputEvent) -> ControlInputSnapshot {
        self.capture_input_with_origin(tree, event, InputOrigin::Real)
    }

    /// Captures the input origin for callers dispatching a classified sample through the tree.
    pub fn capture_input_with_origin(
        &self,
        tree: &UiTree,
        event: &InputEvent,
        origin: InputOrigin,
    ) -> ControlInputSnapshot {
        self.capture_input_for_device(tree, event, origin, InputDeviceId::DEFAULT)
    }

    /// Captures pre-dispatch state belonging to the event's physical pointer device.
    pub fn capture_input_for_device(
        &self,
        tree: &UiTree,
        event: &InputEvent,
        origin: InputOrigin,
        device: InputDeviceId,
    ) -> ControlInputSnapshot {
        let seat = tree.seat_for_input(event, device);
        let focus = tree.focused_for_seat(seat);
        let capture = match *event {
            InputEvent::PointerDown { id, .. }
            | InputEvent::PointerUp { id, .. }
            | InputEvent::PointerMove { id, .. }
            | InputEvent::PointerCancel { id }
            | InputEvent::PointerLeave { id } => tree.pointer_capture_for_device(device, id),
            _ => None,
        };
        ControlInputSnapshot {
            seat,
            focus,
            pin_paste: self.capture_pin_paste(tree, event, focus),
            action_start: tree.pending_actions().len(),
            physical_pointer: origin == InputOrigin::Real,
            pointer_device: device,
            composing: focus.is_some_and(|node| tree.marked_range_utf16(node).is_some()),
            ime_commit: matches!(event, InputEvent::TextCommit(_))
                && focus.is_some_and(|node| tree.text_commit_is_ime(node)),
            capture,
            capture_token: capture
                .and_then(|capture| tree.controller_capture_token_for_device(device, capture.id)),
            gesture: capture.and_then(|capture| {
                tree.pointer_gesture_for_device(
                    tree.interaction_root(capture.target),
                    device,
                    capture.id,
                    capture.button,
                )
            }),
        }
    }

    /// Routes a host-supplied operation through the surface and seat's control eligibility checks.
    ///
    /// Returns the affected edit key, if any. Some activations emit an action without an edit.
    pub fn handle(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        input: ControlInput,
    ) -> Option<EditKey> {
        self.handle_with_reason(tree, store, surface, input, ChangeReason::Programmatic)
    }

    pub(super) fn handle_with_reason(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        input: ControlInput,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        self.handle_with_activation(tree, store, surface, input, reason, false)
    }

    fn handle_with_activation(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        input: ControlInput,
        reason: ChangeReason,
        enter: bool,
    ) -> Option<EditKey> {
        if !self.owns(tree, store) {
            return None;
        }
        let attached = if matches!(input.event, ControlEvent::Activate) {
            self.activate_attached_popover(
                tree,
                store,
                EditOrigin {
                    target: input.target,
                    surface,
                    seat: input.seat,
                    source: input.source,
                },
            )
        } else {
            None
        };
        let Some((id, target)) = self
            .text_field_at(tree, input.target)
            .map(|id| (id, input.target))
            .or_else(|| self.target(tree, input.target))
        else {
            return attached;
        };
        let control = &self.controls[id];
        if matches!(input.event, ControlEvent::Cancel) {
            let key = control.edit_key().filter(|key| key.seat == input.seat)?;
            self.cancel_edit(tree, id, false, reason);
            if let Some(editor) = self.text_field_input(id) {
                let _ = tree.cancel_text_editing(editor);
            }
            self.project(tree, id);
            return Some(key);
        }
        if matches!(input.event, ControlEvent::Activate)
            && tree.can_interact_for_seat(surface, input.seat, target, Interaction::Activate)
            && !control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            let seat = input.seat;
            let source = input.source;
            match control.behavior {
                Behavior::Tabs(_)
                    if self
                        .part_owner(target)
                        .is_some_and(|part| part.part == CLOSE) =>
                {
                    return self.request_tab_close(tree, surface, id, target, seat, source);
                }
                Behavior::DragNumber(ref number) => {
                    let proposal = number.button_step(control, self.part_owner(target)?.part)?;
                    return self.commit_value_proposal(
                        tree,
                        store,
                        id,
                        EditOrigin {
                            target,
                            surface,
                            seat,
                            source,
                        },
                        proposal,
                    );
                }
                Behavior::Choices(_) => {
                    return self
                        .activate_choices(tree, store, surface, id, target, seat, source)
                        .or(attached);
                }
                Behavior::Form(_) => {
                    return self.activate_form(tree, store, surface, id, target, seat, source);
                }
                Behavior::Collection(_) => {
                    return self
                        .activate_collection(tree, store, surface, id, target, seat, source, false)
                        .edit_key;
                }
                Behavior::Disclosure(_) => {
                    return self
                        .activate_disclosure(tree, store, surface, id, target, seat, source);
                }
                Behavior::Menus(_) => {
                    return self
                        .activate_menus(tree, store, surface, id, target, seat, source, enter);
                }
                Behavior::Layers(_) => {
                    return self.activate_layers(
                        tree,
                        store,
                        id,
                        EditOrigin {
                            surface,
                            target,
                            seat,
                            source,
                        },
                    );
                }
                Behavior::Feedback(_) => {
                    return self.activate_feedback(tree, store, surface, id, target, seat, source);
                }
                Behavior::Carousel(_) => {
                    return super::carousel::Carousel::activate(
                        self,
                        tree,
                        store,
                        id,
                        EditOrigin {
                            target,
                            surface,
                            seat,
                            source,
                        },
                    );
                }
                Behavior::TreeView(_) => {
                    return self.activate_tree_view(tree, store, surface, id, target, seat, source);
                }
                _ => {}
            }
        }
        if attached.is_some() {
            return attached;
        }
        let origin = EditOrigin {
            target,
            surface,
            seat: input.seat,
            source: input.source,
        };
        let value = match input.event {
            ControlEvent::Activate => {
                let proposal = control.behavior.activation(target, control.read_view())?;
                return self.commit_value_proposal(tree, store, id, origin, proposal);
            }
            ControlEvent::Commit(value) => {
                let proposal = EditProposal::absolute(value, EditPhase::Commit, reason);
                return self.commit_value_proposal(tree, store, id, origin, proposal);
            }
            ControlEvent::Preview(value) => Some(value),
            ControlEvent::Begin => None,
            ControlEvent::Cancel => return None,
        };
        if !self.value_edit_allowed(tree, store, id, origin, value.as_ref()) {
            return None;
        }
        let field_changed = self.field_proposal_changed(id, value.as_ref());
        let key = self.begin_edit(tree, id, origin, reason)?;
        if field_changed {
            self.invalidate_field_validation(id);
        }
        self.start_host_edit(tree, store, id);
        if let Some(value) = value {
            self.preview_edit(
                tree,
                id,
                EditProposal::absolute(value, EditPhase::Live, reason),
            )?;
        }
        self.project(tree, id);
        Some(key)
    }

    fn value_edit_allowed(
        &self,
        tree: &UiTree,
        store: &DataStore,
        id: ControlId,
        origin: EditOrigin,
        value: Option<&UiValue>,
    ) -> bool {
        let control = &self.controls[id];
        control.spec.value_port().is_some()
            && control.writable()
            && !control.port.is_secret(store)
            && !(control.spec.kind == ControlKind::PinInput
                && self.pin_input_has_private_editor(id))
            && (control.spec.kind != ControlKind::Field
                || (self.text_field_at(tree, origin.target) == Some(id)
                    && !tree
                        .semantic_flags(origin.target)
                        .contains(SemanticsFlags::SECRET)))
            && tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                Interaction::Edit,
            )
            && control
                .part(INPUT)
                .is_none_or(|node| tree.marked_range_utf16(node).is_none())
            && value.is_none_or(|value| control.accepts_edit(value))
    }

    fn field_proposal_changed(&self, id: ControlId, value: Option<&UiValue>) -> bool {
        let control = &self.controls[id];
        control.spec.kind == ControlKind::Field
            && value.is_some_and(|value| {
                value
                    != control
                        .value_state
                        .logical_draft()
                        .unwrap_or_else(|| control.accepted_value())
            })
    }

    pub(super) fn commit_value_proposal(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        mut proposal: EditProposal,
    ) -> Option<EditKey> {
        if !self.value_edit_allowed(tree, store, id, origin, Some(&proposal.value)) {
            return None;
        }
        let control = &self.controls[id];
        if control.accepted == UiValue::Null && control.port.writes_locally(store) {
            // A mounted nullable scalar has no numeric baseline for relative edits.
            proposal = EditProposal::absolute(proposal.value, proposal.phase, proposal.reason);
        }
        let field_changed = self.field_proposal_changed(id, Some(&proposal.value));
        self.begin_edit(tree, id, origin, proposal.reason)?;
        if field_changed {
            self.invalidate_field_validation(id);
        }
        if proposal.reason == ChangeReason::Typing
            && self.controls[id]
                .draft
                .as_ref()
                .is_some_and(|draft| draft.reason == ChangeReason::ImeCommit)
        {
            proposal.reason = ChangeReason::ImeCommit;
        }
        self.preview_edit(tree, id, proposal)?;
        self.submit(tree, store, id)
    }

    /// Routes input through the core before handling activation, roving focus and numeric edits.
    pub fn dispatch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: impl Into<InputSample>,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.dispatch_for_pointer(tree, store, surface, event, options, (None, None))
    }

    /// Routes an input through Core and Base with the adapter's physical device and
    /// optional press credential. A press credential supplies its own device.
    pub fn dispatch_for_pointer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: impl Into<InputSample>,
        options: DispatchOptions<'_>,
        pointer: (Option<InputDeviceId>, Option<PointerSequenceKey>),
    ) -> InputResponse {
        let sample = event.into();
        let event = &sample.event;
        let (device, press) = pointer;
        let device = press
            .map(|press| press.device)
            .or(device)
            .unwrap_or_default();
        let snapshot = self.capture_input_for_device(tree, event, sample.origin, device);
        if sample.origin != InputOrigin::TouchEmulated
            && let Some(response) =
                self.prepare_input(tree, store, surface, event, options, snapshot)
        {
            return response;
        }
        let mut response = self.dispatch_core_input_for_pointer(
            tree,
            store,
            surface,
            sample.clone(),
            options,
            pointer,
        );
        self.route_input_with_hit_filter(
            tree,
            store,
            surface,
            event,
            snapshot,
            &mut response,
            options.hit_filter,
            false,
        );
        response
    }

    /// Dispatches Core input with Base's gesture candidates. Hosts can apply clipboard effects
    /// to the response before passing it to [`Self::route_host_input`].
    pub fn dispatch_core_input(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        surface: NodeId,
        sample: InputSample,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.dispatch_core_input_for_pointer(tree, store, surface, sample, options, (None, None))
    }

    /// Dispatches native pointer input with the adapter's device and optional press credential.
    /// Capture the pre-dispatch state with [`Self::capture_input_for_device`] using the press
    /// credential's device, or the adapter's device when there is no press credential.
    pub fn dispatch_core_input_for_pointer(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        surface: NodeId,
        mut sample: InputSample,
        options: DispatchOptions<'_>,
        (device, press): (Option<InputDeviceId>, Option<PointerSequenceKey>),
    ) -> InputResponse {
        if self.owns(tree, store) {
            self.sample_floating_hover_time(tree);
        }
        if matches!(sample.event, InputEvent::TextCommit(_))
            && self.owns(tree, store)
            && let Some(response) = self.filter_pin_input_sample(tree, surface, &mut sample)
        {
            return response;
        }
        if sample.origin != InputOrigin::TouchEmulated {
            let pointer_device = press
                .map(|key| key.device)
                .or(device)
                .unwrap_or(InputDeviceId::DEFAULT);
            let seat = tree.seat_for_input(&sample.event, pointer_device);
            self.offer_number_wheel(tree, store, surface, seat, &sample.event, options);
        }
        let collect_primary = matches!(
            sample.event,
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                ..
            }
        ) && self.owns(tree, store);
        let mut collect = |collector: &mut fret_core::input::GestureCollector<'_>| {
            self.collect_choice_gesture(collector, store);
            self.collect_slider_gesture(collector, store);
        };
        let pointer = PointerDispatchOptions {
            device,
            collect_gestures: collect_primary.then_some(&mut collect),
        };
        if let Some(press) = press {
            tree.dispatch_with_pointer_sequence(surface, sample, options, pointer, press)
        } else {
            tree.dispatch_with_pointer_options(surface, sample, options, pointer)
        }
    }

    /// Prepares Base controllers for split dispatch, including offering a wheel candidate.
    /// When this returns a response, skip dispatch and [`Self::route_input`] for the event.
    pub fn pre_dispatch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        options: DispatchOptions<'_>,
        snapshot: ControlInputSnapshot,
    ) -> Option<InputResponse> {
        let response = self.prepare_input(tree, store, surface, event, options, snapshot);
        if response.is_none() {
            self.offer_number_wheel(tree, store, surface, snapshot.seat, event, options);
        }
        response
    }

    fn prepare_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        options: DispatchOptions<'_>,
        snapshot: ControlInputSnapshot,
    ) -> Option<InputResponse> {
        if !self.owns(tree, store) {
            return None;
        }
        self.retire_stale_edits(tree);
        if let Some(response) = super::input_capture::InputCapture::intercept_pre_dispatch(
            self,
            tree,
            store,
            surface,
            snapshot.pointer_device,
            event,
        ) {
            return Some(response);
        }
        if !snapshot.composing
            && let Some(response) = self.route_menu_entry_key(tree, surface, snapshot.seat, event)
        {
            return Some(response);
        }
        if matches!(
            event,
            InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. }
        ) && let Some((id, node)) = snapshot.focus.and_then(|node| self.number_input(node))
            && self.controls[id].writable()
            && !self.controls[id].waiting_for_receipt()
            && !tree.is_text_editing(node)
            && tree.window_has_focus(surface)
            && tree.input_route_policy_for_seat(surface, snapshot.seat, node)
                != InputRoutePolicy::EngineOnly
            && tree.can_interact_for_seat(surface, snapshot.seat, node, Interaction::Edit)
        {
            tree.set_text_editing(node, true);
        }
        if matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Space)
            && let Some(node) = snapshot.focus
            && let Some((id, _)) = self.target(tree, node)
        {
            let now = crate::Typeahead::input_time(tree);
            let active = self
                .collection(id)
                .is_some_and(|collection| collection.typeahead_active(now))
                || self
                    .tree_view(id)
                    .is_some_and(|view| view.typeahead_active(now))
                || self.menu_typeahead_active(tree, snapshot.seat, node, now);
            tree.set_control_typeahead_space(node, active && !snapshot.composing);
        }
        if snapshot.composing
            && let InputEvent::PointerDown { point, .. } = *event
            && let Some((id, _)) = tree
                .hit_test_with(surface, point, options.hit_filter)
                .and_then(|target| self.target(tree, target))
            && snapshot
                .focus
                .and_then(|node| self.number_input(node))
                .is_some_and(|(editor_id, _)| editor_id == id)
        {
            return Some(InputResponse {
                consumed: true,
                target: snapshot.focus,
                verdict: InputRoutingVerdict::Ime,
                ..Default::default()
            });
        }
        None
    }

    /// Handles the result of an event already dispatched through the tree by a host.
    /// Call this once per event using the snapshot from [`Self::capture_input`].
    #[allow(clippy::too_many_arguments)]
    pub fn route_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
    ) {
        self.route_input_with_hit_filter(
            tree, store, surface, event, snapshot, response, None, false,
        );
    }

    /// Routes control input while leaving managed layer dismissal decisions to the host.
    #[allow(clippy::too_many_arguments)]
    pub fn route_host_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
    ) {
        self.route_input_with_hit_filter(
            tree, store, surface, event, snapshot, response, None, true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn route_input_with_hit_filter(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
        filter: Option<&HitFilter<'_>>,
        defer_dismissals: bool,
    ) {
        if response.suppressed || !self.owns(tree, store) {
            return;
        }
        let seat = response.seat;
        self.route_radial_trigger_sample(tree, store, surface, event, response);
        if event.scroll_delta().is_some()
            && let Some(target) = tree.take_number_wheel_sample(surface)
        {
            self.commit_number_wheel(tree, store, surface, seat, event, target);
            return;
        }
        if response.ime_owned {
            self.project_focused_pin_slots(tree, seat, snapshot.focus);
            if matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape)
                && let Some(node) = snapshot.focus
                && tree.marked_range_utf16(node).is_none()
                && let Some(id) = self.part_owner(node).map(|owner| owner.control)
            {
                self.sync_collection_editor_text(tree, id, node);
                if self.number_input(node).is_some() {
                    self.project(tree, id);
                }
            }
            return;
        }
        let gamepad_axis_for_ui = matches!(event, InputEvent::GamepadAxis { .. })
            && tree.window_has_focus(surface)
            && tree.input_route_policy_for_seat(surface, seat, snapshot.focus.unwrap_or(surface))
                != InputRoutePolicy::EngineOnly;
        let control_owned = match response.verdict {
            InputRoutingVerdict::ControlDefault | InputRoutingVerdict::ConsumedByUi => true,
            InputRoutingVerdict::PassToEngine if gamepad_axis_for_ui => true,
            InputRoutingVerdict::Capture => matches!(
                event,
                InputEvent::PointerMove { .. } | InputEvent::PointerUp { .. }
            ),
            InputRoutingVerdict::Ime => matches!(
                event,
                InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. }
            ),
            InputRoutingVerdict::PassToEngine
            | InputRoutingVerdict::CleanupOnly
            | InputRoutingVerdict::Command
            | InputRoutingVerdict::ChordPrefix => false,
        };
        if !control_owned {
            let cleaned =
                self.cleanup_routed_input(tree, store, surface, event, snapshot, defer_dismissals);
            response.consumed |= cleaned && response.verdict == InputRoutingVerdict::CleanupOnly;
            if let Some(lock) = tree.take_pointer_lock_request() {
                response.pointer_lock = Some(lock);
            }
            return;
        }
        self.hover_switch_menu(tree, store, surface, event, snapshot.pointer_device, filter);
        let ControlInputSnapshot {
            seat: _,
            focus: before,
            pin_paste,
            composing,
            ime_commit,
            capture: capture_before,
            capture_token: capture_token_before,
            gesture: gesture_before,
            action_start,
            physical_pointer,
            pointer_device,
        } = snapshot;
        if matches!(event, InputEvent::PointerUp { .. }) {
            self.emit_tree_drop(tree, surface, seat, action_start);
        }
        let editor = before.and_then(|node| self.number_input(node));
        let source = input_source(tree, seat, event);
        let confirm = matches!(event, InputEvent::KeyDown { stroke, repeat: false } if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut());
        let escape = matches!(event, InputEvent::Cancel { .. })
            || matches!(event, InputEvent::KeyDown { stroke, repeat: false } if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut());
        let mut confirmed_field_edit = false;
        if let Some((id, node)) = editor {
            let origin = EditOrigin {
                target: node,
                surface,
                seat,
                source: ChangeSource::Keyboard,
            };
            let blurred = tree.focused_for_seat(seat) != Some(node)
                || !tree.window_has_focus(tree.interaction_root(node));
            if blurred && self.number_text_pending(id, seat) {
                match self.update_number_text(tree, store, origin, true, ChangeReason::Blur) {
                    Some(NumberTextOutcome::Rejected) => {
                        self.end_blurred_number_edit(tree, id, seat)
                    }
                    None | Some(NumberTextOutcome::Cancelled) => {
                        self.cancel_edit(tree, id, false, ChangeReason::Blur);
                        self.project(tree, id);
                    }
                    Some(
                        NumberTextOutcome::Edited
                        | NumberTextOutcome::Committed
                        | NumberTextOutcome::AwaitingReceipt,
                    ) => {}
                }
            } else if !composing
                && escape
                && self.controls[id]
                    .edit_key()
                    .is_some_and(|key| key.seat == seat)
            {
                self.cancel_edit(tree, id, false, ChangeReason::Escape);
                self.project(tree, id);
                response.consumed = true;
            } else if !composing && confirm && seat == SeatId::PRIMARY {
                confirmed_field_edit = self
                    .update_number_text(tree, store, origin, true, ChangeReason::Typing)
                    .is_some();
                response.consumed |= confirmed_field_edit;
            } else if seat == SeatId::PRIMARY
                && tree.marked_range_utf16(node).is_none()
                && response.target == Some(node)
                && (matches!(event, InputEvent::TextCommit(_))
                    || (!composing
                        && matches!(event, InputEvent::KeyDown { .. })
                        && tree.is_text_editing(node)))
            {
                let reason = if ime_commit {
                    ChangeReason::ImeCommit
                } else {
                    ChangeReason::Typing
                };
                let _ = self.update_number_text(tree, store, origin, false, reason);
            }
        }
        if let InputEvent::PointerUp {
            id,
            button: PointerButton::Primary,
            ..
        } = *event
        {
            let pointer = (pointer_device, id);
            let submit = capture_before.is_some_and(|capture| {
                capture.button == PointerButton::Primary
                    && response.target == Some(capture.target)
                    && self.released_scrub(tree, surface, pointer, capture.target, gesture_before)
            });
            response.consumed |=
                self.finish_scrub(tree, store, pointer, submit, ChangeReason::CaptureLost);
        } else {
            response.consumed |= self.route_pointer(
                tree,
                store,
                surface,
                event,
                response.target,
                (pointer_device, seat),
                filter,
            );
        }
        let mut input = RoutedInput {
            tree,
            store,
            surface,
            event,
            seat,
            before,
            target: response
                .target
                .or_else(|| gamepad_axis_for_ui.then_some(before).flatten()),
            composing,
            ime_commit,
            confirmed_field_edit,
            capture_before,
            capture_token_before,
            gesture_before,
            hit_filter: filter,
            defer_dismissals,
            physical_pointer,
            pointer_device,
            cleanup_only: false,
        };
        let text_edit = self.route_text_field(&mut input, pin_paste);
        input.confirmed_field_edit |= text_edit;
        let collection_first = self.collection_enter_precedes_form(&input);
        let collection_commit = collection_first && self.route_collection(&mut input);
        input.confirmed_field_edit |= collection_commit;
        let mut routed = text_edit
            | collection_commit
            | self.route_number_step_hold(&mut input)
            | self.route_tabs_input(&mut input)
            | self.route_number_key(&mut input)
            | self.route_choices(&mut input)
            | self.route_form(&mut input, action_start)
            | self.route_range(&mut input)
            | (!collection_first && self.route_collection(&mut input))
            | self.route_disclosure(&mut input)
            | self.route_menus(&mut input);
        let (layer_routed, click_through_dismissed) = self.route_layers(&mut input);
        let escape_handled = response.consumed || routed || layer_routed;
        routed |= layer_routed
            | self.route_feedback(&mut input, escape_handled)
            | self.route_tree_view(&mut input)
            | self.route_leaf(&mut input);
        let confirmed_field_edit = input.confirmed_field_edit;
        response.consumed |= routed || click_through_dismissed;
        if gamepad_axis_for_ui && routed && response.verdict == InputRoutingVerdict::PassToEngine {
            response.verdict = InputRoutingVerdict::ControlDefault;
        }
        if !routed && let Some(target) = tree.input_control_key() {
            let key = match event {
                InputEvent::KeyDown { stroke, .. } => Some(stroke.key.clone()),
                InputEvent::Navigate { direction, .. } => Some(KeyCode::Arrow(*direction)),
                _ => None,
            };
            if let Some(key) = key
                && let Some((id, header)) = self.target(tree, target)
                && let Behavior::Tabs(tabs) = &self.controls[id].behavior
                && let Some(next) = tabs.navigate(tree, surface, seat, header, &key)
            {
                let step = tabs::step(
                    tabs,
                    tabs::Event::Navigate(next),
                    self.controls[id].read_view(),
                );
                let focused = matches!(step.effects.as_slice(), [EffectOp::Focus(node)] if tree.set_focus_for_seat(surface, seat, *node));
                if focused {
                    if let Behavior::Tabs(tabs) = &mut self.controls[id].behavior {
                        tabs.roving = step.changes;
                    }
                    self.project(tree, id);
                    if let Some(proposal) = step.proposal {
                        self.handle_with_reason(
                            tree,
                            store,
                            surface,
                            ControlInput {
                                target: next,
                                source,
                                seat,
                                event: ControlEvent::Commit(proposal.value),
                            },
                            proposal.reason,
                        );
                    }
                }
                response.consumed = true;
            }
        }
        if !composing
            && !confirmed_field_edit
            && !routed
            && let Some(target) = tree.input_activation()
            && !self.is_authored_palette_option(tree, target)
        {
            response.consumed |= self
                .handle_with_activation(
                    tree,
                    store,
                    surface,
                    ControlInput {
                        target,
                        source,
                        seat,
                        event: ControlEvent::Activate,
                    },
                    ChangeReason::Programmatic,
                    confirm,
                )
                .is_some();
        }
        if !defer_dismissals {
            response.consumed |= self.resolve_routed_dismissals(tree, store, surface, None);
        }
        self.settle_logical_focus(tree);
        super::carousel::Carousel::refresh_timers(self, tree);
        if let Some(lock) = tree.take_pointer_lock_request() {
            response.pointer_lock = Some(lock);
        }
    }

    fn route_leaf(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let Some((id, _)) = input
            .tree
            .input_control_key()
            .and_then(|target| self.target(input.tree, target))
            .or_else(|| {
                input
                    .target
                    .or(input.before)
                    .and_then(|target| self.target(input.tree, target))
            })
        else {
            return false;
        };
        match self.controls[id].behavior {
            Behavior::Carousel(_) => super::carousel::Carousel::route(self, id, input),
            Behavior::Typewriter(_) => super::typewriter::Typewriter::route(self, id, input),
            Behavior::SlotTransfer(_) => super::slot_transfer::SlotTransfer::route(self, id, input),
            Behavior::InputCapture(_) => super::input_capture::InputCapture::route(self, id, input),
            _ => false,
        }
    }

    fn cleanup_routed_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        defer_dismissals: bool,
    ) -> bool {
        self.cancel_lost_scrubs(tree, store, event);
        self.retire_stale_edits(tree);
        let window_blurred =
            matches!(event, InputEvent::WindowFocus(false)) && !tree.window_has_focus(surface);
        let mut input = RoutedInput {
            tree,
            store,
            surface,
            event,
            seat: snapshot.seat,
            before: snapshot.focus,
            target: None,
            composing: snapshot.composing,
            ime_commit: snapshot.ime_commit,
            confirmed_field_edit: false,
            capture_before: snapshot.capture,
            capture_token_before: snapshot.capture_token,
            gesture_before: snapshot.gesture,
            hit_filter: None,
            defer_dismissals: defer_dismissals || !window_blurred,
            physical_pointer: snapshot.physical_pointer,
            pointer_device: snapshot.pointer_device,
            cleanup_only: true,
        };
        self.cleanup_range_drags(&mut input);
        let mut consumed =
            self.cleanup_choices(&mut input) | self.route_number_step_hold(&mut input);
        consumed |= super::slot_transfer::SlotTransfer::cleanup(self, &mut input);
        self.cleanup_tab_presses(&mut input);
        if matches!(
            event,
            InputEvent::PointerMove { .. } | InputEvent::PointerDown { .. }
        ) {
            self.cleanup_toast_hover(&mut input);
        }
        if matches!(event, InputEvent::PointerMove { .. }) {
            self.route_layers(&mut input);
        }
        if matches!(
            event,
            InputEvent::WindowFocus(_)
                | InputEvent::PointerCancel { .. }
                | InputEvent::PointerLeave { .. }
        ) {
            self.hover_switch_menu(
                input.tree,
                input.store,
                surface,
                event,
                input.pointer_device,
                None,
            );
            if window_blurred
                && let Some(node) = input
                    .before
                    .filter(|&node| input.tree.interaction_root(node) == surface)
                && let Some(id) = self
                    .number_input(node)
                    .map(|(id, _)| id)
                    .or_else(|| self.text_field_at(input.tree, node))
                && let Some(draft) = self.controls[id].draft.as_ref()
                && draft.key.seat == snapshot.seat
                && draft.phase == DraftPhase::Editing
            {
                self.cancel_edit(input.tree, id, false, ChangeReason::Blur);
                self.project(input.tree, id);
            }
        }
        if matches!(
            event,
            InputEvent::WindowFocus(_)
                | InputEvent::PointerUp { .. }
                | InputEvent::PointerCancel { .. }
                | InputEvent::PointerLeave { .. }
                | InputEvent::Cancel { .. }
        ) || matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())
        {
            consumed |= self.route_menus(&mut input);
            let (layer_routed, click_through_dismissed) = self.route_layers(&mut input);
            consumed |= layer_routed || click_through_dismissed;
            self.route_feedback(&mut input, consumed);
            self.route_tree_view(&mut input);
            self.route_collection(&mut input);
        }
        if window_blurred && !defer_dismissals {
            consumed |= self.resolve_routed_dismissals(
                input.tree,
                input.store,
                surface,
                Some(DismissReason::Blur),
            );
        }
        if let Some(capture) = input.capture_before
            && let Some((id, _)) = self.target(input.tree, capture.target)
            && matches!(self.controls[id].behavior, Behavior::Carousel(_))
        {
            consumed |= super::carousel::Carousel::route(self, id, &mut input);
        }
        self.settle_logical_focus(input.tree);
        super::carousel::Carousel::refresh_timers(self, input.tree);
        self.project_focused_pin_slots(input.tree, snapshot.seat, snapshot.focus);
        consumed
    }

    fn resolve_routed_dismissals(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        reason: Option<DismissReason>,
    ) -> bool {
        let attempts = tree.take_matching_dismiss_attempts(|attempt| {
            attempt.surface == surface
                && reason.is_none_or(|reason| attempt.reason == reason)
                && self.part_owner(attempt.root).is_some_and(|owner| {
                    match &self.controls[owner.control].behavior {
                        Behavior::Menus(_) => true,
                        Behavior::Collection(collection) => collection.is_controlled_open(),
                        _ => false,
                    }
                })
        });
        let mut consumed = false;
        for attempt in attempts {
            consumed |= self.dismiss_attempt(tree, store, attempt);
        }
        consumed
    }

    /// Whether a layer dismissal must be routed through its Base value port.
    pub fn manages_dismissal(&self, root: NodeId) -> bool {
        self.part_owner(root).is_some_and(|owner| {
            matches!(
                self.controls[owner.control].behavior,
                Behavior::Menus(_) | Behavior::Layers(_) | Behavior::Collection(_)
            )
        })
    }

    /// Processes a dismissal request dequeued by an embedding host.
    pub fn dismiss_attempt(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        attempt: fret_core::behaviors::DismissAttempt,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(owner) = self.part_owner(attempt.root) else {
            return false;
        };
        self.dismiss_menus(tree, store, owner.control, attempt)
            || self.dismiss_layers(tree, store, owner.control, attempt)
            || self.resolve_collection_dismissal(tree, store, attempt, true)
    }

    /// Routes an accessibility request and returns its edit key, if any.
    ///
    /// Use [`Self::dispatch_semantic_detailed`] to observe handling without an edit.
    pub fn dispatch_semantic(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        self.dispatch_semantic_detailed(tree, store, surface, seat, request)
            .edit_key
    }

    /// Validates the live semantic target and routes the action on the supplied surface and seat.
    ///
    /// Reports both the edit and whether the action was handled or consumed.
    pub fn dispatch_semantic_detailed(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> SemanticDispatch {
        let target = request.target;
        if !self.owns(tree, store)
            || request.semantics_id != tree.semantics_id(target)
            || !tree.semantic_action_allowed(surface, target, request.action)
        {
            return SemanticDispatch::default();
        }
        if request.action == SemanticsActions::SHOW_CONTEXT_MENU {
            return SemanticDispatch {
                handled: self.show_context_menu(tree, store, surface, seat, request),
                ..Default::default()
            };
        }
        if request.action == SemanticsActions::ACTIVATE {
            tree.dismiss_tooltip_on_activation(surface, target);
        }
        if let Some((id, owner)) = self.target(tree, target) {
            let control = &self.controls[id];
            if let Behavior::DragNumber(number) = &control.behavior
                && number.scrub_active(control)
            {
                return SemanticDispatch {
                    consumed_activate: request.action == SemanticsActions::ACTIVATE,
                    ..Default::default()
                };
            }
            match (request.action, self.controls[id].spec.kind) {
                (
                    SemanticsActions::ACTIVATE,
                    ControlKind::MenuItemCheckbox | ControlKind::MenuItemRadio,
                ) if tree.can_interact_for_seat(surface, seat, owner, Interaction::Activate) => {
                    let source = ChangeSource::Programmatic;
                    let click = tree.with_input_origin(surface, seat, |tree| {
                        tree.trigger_for_seat(owner, &EventKind::Click, source, seat)
                    });
                    let edit_key =
                        self.activate_menus(tree, store, surface, id, owner, seat, source, false);
                    return SemanticDispatch {
                        handled: click || edit_key.is_some(),
                        edit_key,
                        consumed_activate: true,
                    };
                }
                (SemanticsActions::ACTIVATE, ControlKind::Carousel)
                    if super::carousel::Carousel::activate_autoplay_toggle(
                        self,
                        tree,
                        id,
                        EditOrigin {
                            target: owner,
                            surface,
                            seat,
                            source: ChangeSource::Programmatic,
                        },
                    ) =>
                {
                    return SemanticDispatch {
                        handled: true,
                        consumed_activate: true,
                        edit_key: None,
                    };
                }
                (SemanticsActions::ACTIVATE, ControlKind::Typewriter) => {
                    let handled = super::typewriter::Typewriter::activate_semantic(
                        self, tree, id, surface, target, seat,
                    );
                    return SemanticDispatch {
                        handled,
                        edit_key: None,
                        consumed_activate: handled,
                    };
                }
                (SemanticsActions::ACTIVATE, ControlKind::InputCapture) => {
                    let handled = super::input_capture::InputCapture::arm_semantic(
                        self, tree, id, surface, seat,
                    );
                    return SemanticDispatch {
                        handled,
                        edit_key: None,
                        consumed_activate: handled,
                    };
                }
                (SemanticsActions::ACTIVATE, ControlKind::SlotTransfer) => {
                    let handled = super::slot_transfer::SlotTransfer::activate_semantic(
                        self, tree, id, surface, target, seat,
                    );
                    return SemanticDispatch {
                        handled,
                        edit_key: None,
                        consumed_activate: handled,
                    };
                }
                (SemanticsActions::ACTIVATE, ControlKind::HoldButton) => {
                    let (handled, edit_key) = self.confirm_hold(
                        tree,
                        id,
                        surface,
                        owner,
                        seat,
                        ChangeSource::Programmatic,
                    );
                    return SemanticDispatch {
                        handled,
                        edit_key,
                        consumed_activate: handled,
                    };
                }
                (SemanticsActions::ACTIVATE, _)
                    if self.collection(id).is_some()
                        && tree.can_interact_for_seat(
                            surface,
                            seat,
                            owner,
                            Interaction::Activate,
                        ) =>
                {
                    return self.activate_collection(
                        tree,
                        store,
                        surface,
                        id,
                        owner,
                        seat,
                        ChangeSource::Programmatic,
                        true,
                    );
                }
                (SemanticsActions::EDIT_TEXT, _) => {
                    return SemanticDispatch {
                        handled: self.semantic_collection_edit(tree, surface, seat, id, target),
                        ..Default::default()
                    };
                }
                (SemanticsActions::EXPAND | SemanticsActions::COLLAPSE, ControlKind::TreeView) => {
                    return SemanticDispatch::from_edit(
                        self.semantic_tree_view(tree, store, surface, seat, request),
                    );
                }
                _ => {}
            }
        }
        SemanticDispatch::from_edit(
            self.dispatch_semantic_edit(tree, store, surface, seat, request),
        )
    }

    fn dispatch_semantic_edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        let target = request.target;
        let event = match request.action {
            SemanticsActions::ACTIVATE | SemanticsActions::EXPAND | SemanticsActions::COLLAPSE => {
                ControlEvent::Activate
            }
            SemanticsActions::SET_VALUE
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT => {
                let (id, _) = self.target(tree, target)?;
                let control = &self.controls[id];
                match &control.behavior {
                    Behavior::DragNumber(number) if self.number_input(target).is_some() => {
                        let proposal = number.semantic_proposal(&control.accepted, request)?;
                        return self.commit_value_proposal(
                            tree,
                            store,
                            id,
                            EditOrigin {
                                target,
                                surface,
                                seat,
                                source: ChangeSource::Programmatic,
                            },
                            proposal,
                        );
                    }
                    Behavior::Range(_) => {
                        return self.semantic_range(tree, store, surface, seat, request);
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.handle_with_reason(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source: ChangeSource::Programmatic,
                seat,
                event,
            },
            ChangeReason::Programmatic,
        )
    }

    pub(super) fn target(&self, tree: &UiTree, node: NodeId) -> Option<(ControlId, NodeId)> {
        std::iter::successors(Some(node), |&node| tree.parent(node)).find_map(|node| {
            self.wrapped_menu_trigger_owner(tree, node)
                .or_else(|| self.control(node))
                .or_else(|| self.part_owner(node).map(|owner| owner.control))
                .map(|id| (id, node))
        })
    }

    fn number_input(&self, node: NodeId) -> Option<(ControlId, NodeId)> {
        let owner = self.part_owner(node)?;
        (owner.part == INPUT
            && matches!(
                self.controls[owner.control].behavior,
                Behavior::DragNumber(_)
            ))
        .then_some((owner.control, node))
    }

    pub(crate) fn update_number_text(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        origin: EditOrigin,
        submit: bool,
        reason: ChangeReason,
    ) -> Option<NumberTextOutcome> {
        let node = origin.target;
        let (id, _) = self.number_input(node)?;
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        if !control.writable()
            || !number.valid()
            || control.port.is_secret(store)
            || tree.marked_range_utf16(node).is_some()
            || !tree.can_interact_for_seat(origin.surface, origin.seat, node, Interaction::Edit)
            || number.scrub_active(control)
            || control.draft.is_some() && control.draft_phase() != Some(DraftPhase::Editing)
        {
            return None;
        }
        let text = committed_text(tree, node, control.draft.as_ref())?;
        if control.draft.is_none() && text == number.label(&control.accepted) {
            return None;
        }
        if reason == ChangeReason::Blur
            && matches!(control.issue(), Some(WriteIssue::Rejected(_)))
            && control.draft_text() == Some(text.as_str())
        {
            return Some(NumberTextOutcome::Rejected);
        }
        let phase = if submit {
            EditPhase::Commit
        } else {
            EditPhase::Live
        };
        let value = drag_number::step(
            number,
            drag_number::Event::Text {
                text: &text,
                phase,
                reason,
            },
            control.read_view(),
        )
        .proposal;
        let authored = matches!(control.port(), ValuePort::AuthoredControlled { .. });
        let authored_live = authored && !submit;
        let publish_live = authored_live
            && value
                .as_ref()
                .is_some_and(|proposal| control.draft_value() != Some(&proposal.value));
        self.begin_edit(tree, id, origin, reason)?;
        let control = &mut self.controls[id];
        let draft = control.value_state.draft.as_mut()?;
        if draft.reason != ChangeReason::ImeCommit || !submit {
            draft.reason = reason;
        }
        let valid = value.is_some();
        if let Some(proposal) = &value {
            let changed = draft.text.as_ref() != Some(&text);
            if matches!(&control.value_state.issue, Some(WriteIssue::Rejected(rejection)) if rejection.code == INVALID_NUMBER || changed)
            {
                control.value_state.issue = None;
            }
            if !authored_live {
                control.value_state.set_draft_proposal(proposal);
            }
        } else {
            control.value_state.issue = Some(WriteIssue::Rejected(WriteRejection {
                code: INVALID_NUMBER.into(),
                message: "Enter a finite number".into(),
            }));
        }
        if let Some(proposal) = value.filter(|_| publish_live) {
            if self.controls[id]
                .draft
                .as_ref()
                .is_some_and(|draft| !draft.authored_begin)
            {
                self.preview_edit(
                    tree,
                    id,
                    EditProposal::absolute(proposal.value.clone(), EditPhase::Begin, reason),
                );
                self.start_host_edit(tree, store, id);
            }
            self.preview_edit(tree, id, proposal);
        } else if !authored || valid {
            self.start_host_edit(tree, store, id);
        }
        self.controls[id].draft.as_mut()?.text = Some(text);
        if !valid || !submit {
            self.project(tree, id);
            return Some(if valid {
                NumberTextOutcome::Edited
            } else {
                NumberTextOutcome::Rejected
            });
        }
        if self.submit(tree, store, id).is_none() {
            return Some(NumberTextOutcome::Cancelled);
        }
        let control = &self.controls[id];
        Some(if control.waiting_for_receipt() {
            NumberTextOutcome::AwaitingReceipt
        } else if control.issue().is_some() {
            NumberTextOutcome::Rejected
        } else {
            NumberTextOutcome::Committed
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn route_pointer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        target: Option<NodeId>,
        (device, seat): (InputDeviceId, SeatId),
        filter: Option<&HitFilter<'_>>,
    ) -> bool {
        match *event {
            InputEvent::PointerDown {
                id: pointer,
                button: PointerButton::Primary,
                ..
            } => {
                let identity = (device, pointer);
                if self.scrubs.contains_key(&identity)
                    && self.captured_scrub(tree, identity).is_none()
                {
                    self.finish_scrub(tree, store, identity, false, ChangeReason::CaptureLost);
                }
                let Some(hit) = target else {
                    return false;
                };
                let Some((id, target)) = self.target(tree, hit) else {
                    return false;
                };
                let control = &self.controls[id];
                let Behavior::DragNumber(number) = &control.behavior else {
                    return false;
                };
                let shared = number.scrub_input && control.part(INPUT) == Some(target);
                if !(control.part(HANDLE) == Some(target) || shared)
                    || number.pressed.is_some()
                    || self.scrubs.contains_key(&identity)
                    || control.draft.is_some() && !self.can_replace_rejected_draft(id, seat)
                    || !control.writable()
                    || control.port.is_secret(store)
                    || !number.scrub_group.is_empty()
                        && control.writer_authority(store) == WriterAuthority::ReadOnly
                    || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
                    || control
                        .part(INPUT)
                        .is_some_and(|input| tree.marked_range_utf16(input).is_some())
                {
                    return false;
                }
                if number.scrub_baseline(&control.accepted).is_none() {
                    let mods = tree.input_modifiers();
                    if seat == SeatId::PRIMARY
                        && mods.ctrl
                        && !mods.alt
                        && !mods.meta
                        && let Some(input) = control.part(INPUT)
                        && tree.can_interact_for_seat(
                            surface,
                            SeatId::PRIMARY,
                            input,
                            Interaction::Edit,
                        )
                        && tree.set_focus_for_seat(surface, SeatId::PRIMARY, input)
                    {
                        tree.set_text_editing(input, true);
                        if let Some(edit) = tree.text_edit(input) {
                            let end = edit.draft().encode_utf16().count();
                            let _ = tree.set_text_selection_utf16(input, [0, end]);
                        }
                        return true;
                    }
                    return false;
                }
                let Some(gesture) = tree
                    .pointer_gesture_for_device(surface, device, pointer, PointerButton::Primary)
                    .filter(|_| {
                        tree.pointer_capture_for_device(device, pointer)
                            .is_some_and(|capture| capture.target == hit)
                    })
                else {
                    return false;
                };
                let Ok(candidate) = self.register_control_gesture(
                    tree,
                    gesture,
                    id,
                    target,
                    GestureSpec::AxisDrag {
                        axis: if number.scrub_group.is_empty() {
                            DragAxis::Horizontal
                        } else {
                            DragAxis::Both
                        },
                        slop: tree.gesture_slop(pointer),
                    },
                    false,
                ) else {
                    return false;
                };
                let touch = matches!(pointer, PointerId::Touch(_));
                if !touch
                    && !tree.capture_gesture_edit_pointer(
                        gesture,
                        candidate,
                        PointerCapture {
                            id: pointer,
                            target,
                            button: PointerButton::Primary,
                            pointer_lock: false,
                            cancel_on_escape: true,
                        },
                        PointerLockCursor::Visible,
                    )
                {
                    tree.cancel_gesture_candidate(gesture, candidate);
                    return false;
                }
                self.set_number_press(
                    id,
                    Some(drag_number::Pressed {
                        device,
                        pointer,
                        target,
                        gesture,
                        candidate,
                        capture_token: if touch {
                            None
                        } else {
                            tree.controller_capture_token_for_device(device, pointer)
                        },
                    }),
                );
                self.scrubs.insert(identity, id);
                !touch
            }
            InputEvent::PointerMove { id: pointer, .. } => {
                let identity = (device, pointer);
                if self.captured_scrub(tree, identity).is_none() {
                    return self.finish_scrub(
                        tree,
                        store,
                        identity,
                        false,
                        ChangeReason::CaptureLost,
                    );
                }
                let Some(&id) = self.scrubs.get(&identity) else {
                    return false;
                };
                let press = self.number_press(identity);
                let active = press.or_else(|| Some(self.controls[id].draft.as_ref()?.scrub?.press));
                let Some(active) = active else {
                    return false;
                };
                let arena = tree.gesture_arena();
                if press.is_some()
                    && arena.candidate_state(active.gesture, active.candidate)
                        == Some(CandidateState::Pending)
                {
                    return !matches!(pointer, PointerId::Touch(_));
                }
                let Some([delta, _]) = arena
                    .last_sample(active.gesture)
                    .filter(|sample| sample.candidate == active.candidate)
                    .and_then(|sample| sample.local_delta())
                else {
                    return false;
                };
                let sequence = arena.sequence(active.gesture).copied();
                if press.is_some() && !self.start_scrub(tree, store, surface, id, active, None) {
                    return self.finish_scrub(
                        tree,
                        store,
                        identity,
                        false,
                        ChangeReason::CaptureLost,
                    );
                }
                if let Some(sequence) = sequence {
                    if press.is_some()
                        && let Behavior::DragNumber(number) = &self.controls[id].behavior
                        && !number.scrub_group.is_empty()
                        && let Some(parent) = tree.parent(self.controls[id].root)
                    {
                        self.scrub_groups.insert(
                            identity,
                            ScrubGroup {
                                name: number.scrub_group.clone(),
                                parent,
                                last: sequence.down,
                                members: smallvec![id],
                            },
                        );
                    }
                    if self.scrub_groups.contains_key(&identity) {
                        return self.move_scrub_group(
                            tree,
                            store,
                            active,
                            (sequence, delta),
                            filter,
                            press.is_some(),
                        );
                    }
                }
                self.move_number_scrub(tree, id, delta, tree.input_modifiers());
                true
            }
            InputEvent::PointerCancel { id } => {
                self.finish_scrub(tree, store, (device, id), false, ChangeReason::CaptureLost)
            }
            _ => {
                self.cancel_lost_scrubs(tree, store, event);
                false
            }
        }
    }

    fn route_number_step_hold(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let route = input.pointer_route();
        let ending: SmallVec<[ControlId; 2]> = self
            .number_step_holds
            .iter()
            .filter_map(|(&id, hold)| {
                let lease = hold.lease;
                let contact = lease.matches_input(route);
                let ended = lease.matches_cancel(route)
                    || contact
                        && match *input.event {
                            InputEvent::PointerUp { button, .. } => button == lease.button,
                            InputEvent::PointerMove { point, .. } => {
                                input.cleanup_only
                                    || input
                                        .tree
                                        .hit_test_with(input.surface, point, input.hit_filter)
                                        .is_none_or(|hit| {
                                            !super::within(input.tree, hit, lease.owner.node)
                                        })
                            }
                            _ => false,
                        };
                ended.then_some(id)
            })
            .collect();
        for id in ending {
            self.stop_number_step_hold(input.tree, id);
        }

        if input.cleanup_only
            || !input.physical_pointer
            || !matches!(
                input.event,
                InputEvent::PointerDown {
                    button: PointerButton::Primary,
                    ..
                }
            )
        {
            return false;
        }
        let Some(hit) = input.target else {
            return false;
        };
        let Some((id, target)) = self.target(input.tree, hit) else {
            return false;
        };
        if !matches!(self.controls[id].behavior, Behavior::DragNumber(_))
            || !self
                .part_owner(target)
                .is_some_and(|part| part.control == id && matches!(part.part, INCREASE | DECREASE))
            || self.number_step_holds.contains_key(&id)
        {
            return false;
        }
        let Some(mut lease) = PointerLease::new(input.tree, input.pointer_route(), target) else {
            return false;
        };
        if !input
            .tree
            .pointer_capture_for_device(lease.device(), lease.pointer())
            .is_some_and(|capture| capture.target == hit && capture.button == lease.button)
            || lease
                .gesture
                .and_then(|gesture| input.tree.gesture_arena().sequence(gesture))
                .is_none_or(|sequence| sequence.winner.is_some())
            || !lease.claim(input.tree, None)
        {
            return false;
        }

        // Controller capture replaces the implicit tap, including when this step ends the hold.
        self.number_step_holds.insert(
            id,
            NumberStepHold {
                lease,
                deadline: self.timed.now(input.tree),
            },
        );
        self.run_number_step(input.tree, input.store, id, NUMBER_REPEAT_DELAY);
        true
    }

    fn number_button_step(&self, id: ControlId, target: NodeId) -> Option<EditProposal> {
        let control = self.controls.get(id)?;
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        let owner = self
            .part_owner(target)
            .filter(|owner| owner.control == id)?;
        number.button_step(control, owner.part)
    }

    fn run_number_step(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        delay: Duration,
    ) {
        let Some(hold) = self.number_step_holds.get(&id).copied() else {
            return;
        };
        let lease = hold.lease;
        let target = lease.owner.node;
        let origin = EditOrigin {
            target,
            surface: lease.surface,
            seat: lease.seat(),
            source: lease.pointer().source(),
        };
        if self.controls[id].writer_authority(store) == WriterAuthority::ReadOnly
            || self
                .number_button_step(id, target)
                .and_then(|proposal| self.commit_value_proposal(tree, store, id, origin, proposal))
                .is_none()
        {
            self.stop_number_step_hold(tree, id);
            return;
        }
        self.sync_number_step_hold(tree, id);
        self.schedule_number_step_hold(tree, id, delay);
    }

    fn schedule_number_step_hold(&mut self, tree: &mut UiTree, id: ControlId, delay: Duration) {
        if let Some(hold) = self.number_step_holds.get_mut(&id) {
            hold.deadline = self.timed.now(tree).saturating_add(delay);
            if !self.timed.schedule_deadline(
                tree,
                id,
                hold.lease.owner.node,
                WakeReason::Controller,
                hold.deadline,
            ) {
                self.stop_number_step_hold(tree, id);
            }
        }
    }

    pub(super) fn stop_number_step_hold(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(hold) = self.number_step_holds.remove(&id) {
            self.timed.remove(&id);
            hold.lease.release(tree);
        }
    }

    fn sync_number_step_hold(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(hold) = self.number_step_holds.get(&id)
            && !(hold.lease.is_live(tree)
                && hold.lease.has_capture(tree)
                && self.controls.get(id).is_some_and(|control| {
                    let Behavior::DragNumber(number) = &control.behavior else {
                        return false;
                    };
                    control.issue().is_none()
                        && self.part_owner(hold.lease.owner.node).is_some_and(|part| {
                            part.control == id
                                && (number.button_step(control, part.part).is_some()
                                    || number.button_step_pending(control, part.part))
                        })
                }))
        {
            self.stop_number_step_hold(tree, id);
        }
    }

    pub(super) fn reconcile_number_step_holds(&mut self, tree: &mut UiTree) {
        let active: SmallVec<[ControlId; 2]> = self.number_step_holds.keys().copied().collect();
        for id in active {
            self.sync_number_step_hold(tree, id);
        }
    }

    pub(super) fn advance_number_step_hold(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        self.sync_number_step_hold(tree, id);
        if self
            .number_step_holds
            .get(&id)
            .is_some_and(|hold| hold.deadline <= self.timed.now(tree))
        {
            if self.controls[id].waiting_for_receipt() {
                self.schedule_number_step_hold(tree, id, NUMBER_REPEAT_INTERVAL);
            } else {
                self.run_number_step(tree, store, id, NUMBER_REPEAT_INTERVAL);
            }
        }
    }

    pub(super) fn rebase_number_step_hold(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        old: Duration,
        now: Duration,
    ) {
        if let Some(hold) = self.number_step_holds.get_mut(&id) {
            hold.deadline = now.saturating_add(hold.deadline.saturating_sub(old));
            self.timed.schedule_deadline(
                tree,
                id,
                hold.lease.owner.node,
                WakeReason::Controller,
                hold.deadline,
            );
        }
    }

    fn move_number_scrub(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        delta: f32,
        modifiers: Modifiers,
    ) {
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return;
        };
        let Some(scrub) = control.draft.as_ref().and_then(|draft| draft.scrub) else {
            return;
        };
        let step = drag_number::step(
            number,
            drag_number::Event::Move {
                scrub,
                delta: f64::from(delta),
                modifiers,
            },
            control.read_view(),
        );
        if let Some(proposal) = step.proposal
            && self.preview_edit(tree, id, proposal).is_some()
            && let Some(draft) = self.controls[id].draft.as_mut()
        {
            draft.scrub = step.changes;
            self.project(tree, id);
        }
    }

    fn move_scrub_group(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        press: drag_number::Pressed,
        (sequence, delta): (PointerSequence, f32),
        filter: Option<&HitFilter<'_>>,
        starting: bool,
    ) -> bool {
        let surface = sequence.surface;
        let point = sequence.last;
        let identity = (press.device, press.pointer);
        let group = &self.scrub_groups[&identity];
        if !self.valid_scrub_group(tree, surface, group) {
            return self.finish_scrub(tree, store, identity, false, ChangeReason::CaptureLost);
        }
        let Some(draft) = self.controls[group.members[0]].draft.as_ref() else {
            return false;
        };
        let Some(leader) = draft.scrub else {
            return false;
        };
        let seat = draft.key.seat;
        let tx = TransactionId(draft.key.tx);
        let modifiers = tree.input_modifiers();
        let linked = leader.scale_speed.is_some();
        let mut crossed = SmallVec::<[_; 4]>::new();
        if if linked {
            starting
        } else {
            point[1] != group.last[1]
        } {
            for &root in tree.children(group.parent) {
                let Some(id) = self.control(root).filter(|id| !group.members.contains(id)) else {
                    continue;
                };
                let control = &self.controls[id];
                let Behavior::DragNumber(number) = &control.behavior else {
                    continue;
                };
                if number.scrub_group != group.name || tree.interaction_root(root) != surface {
                    continue;
                }
                let Some(target) = control.part(HANDLE).or_else(|| control.part(INPUT)) else {
                    continue;
                };
                if number.pressed.is_some()
                    || control.draft.is_some() && !self.can_replace_rejected_draft(id, seat)
                    || control.writer_authority(store) == WriterAuthority::ReadOnly
                    || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
                    || control.part(INPUT).is_some_and(|input| {
                        tree.marked_range_utf16(input).is_some()
                            || !tree.can_interact_for_seat(surface, seat, input, Interaction::Edit)
                    })
                {
                    continue;
                }
                if linked {
                    crossed.push((0.0, id, target));
                } else if let Some(bounds) = tree.visual_bounds(root)
                    && let Some((entry, inside)) =
                        pointer_segment_crossing(bounds, group.last, point)
                    && tree
                        .hit_test_with(surface, inside, filter)
                        .and_then(|hit| self.target(tree, hit))
                        .is_some_and(|(owner, _)| owner == id)
                {
                    crossed.push((entry, id, target));
                }
            }
        }
        if !linked {
            crossed.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        for (_, id, target) in crossed {
            let member = drag_number::Pressed {
                target,
                capture_token: None,
                ..press
            };
            if self.start_scrub(tree, store, surface, id, member, Some((tx, leader))) {
                self.scrub_groups
                    .get_mut(&identity)
                    .expect("active scrub group")
                    .members
                    .push(id);
            }
        }
        // Copy IDs one by one so projecting a member can retire the gesture in place.
        self.scrub_groups
            .get_mut(&identity)
            .expect("active scrub group")
            .last = point;
        let mut index = 0;
        while let Some(&id) = self
            .scrub_groups
            .get(&identity)
            .and_then(|group| group.members.get(index))
        {
            self.move_number_scrub(tree, id, delta, modifiers);
            index += 1;
        }
        true
    }

    fn valid_scrub_group(&self, tree: &UiTree, surface: NodeId, group: &ScrubGroup) -> bool {
        group.members.iter().all(|&id| self.controls.get(id).is_some_and(|control| {
            matches!(&control.behavior, Behavior::DragNumber(number) if number.scrub_group == group.name)
                && tree.parent(control.root) == Some(group.parent)
                && tree.interaction_root(control.root) == surface
                && control.writable()
                && control.draft.as_ref().is_some_and(|draft| {
                    draft.matches_nodes(tree, control.root)
                        && tree.can_interact_for_seat(surface, draft.key.seat, draft.target, Interaction::Edit)
                })
        }))
    }

    fn cancel_lost_scrubs(&mut self, tree: &mut UiTree, store: &mut DataStore, event: &InputEvent) {
        let lost: smallvec::SmallVec<[_; 2]> = self
            .scrubs
            .keys()
            .copied()
            .filter(|&id| self.captured_scrub(tree, id).is_none())
            .collect();
        if lost.is_empty() {
            return;
        }
        let reason = match event {
            InputEvent::Cancel { .. } => ChangeReason::Escape,
            InputEvent::KeyDown { stroke, .. }
                if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut() =>
            {
                ChangeReason::Escape
            }
            InputEvent::PointerDown {
                button: PointerButton::Secondary,
                ..
            } => ChangeReason::Programmatic,
            _ => ChangeReason::CaptureLost,
        };
        for pointer in lost {
            self.finish_scrub(tree, store, pointer, false, reason);
        }
    }

    pub(super) fn can_replace_rejected_draft(&self, id: ControlId, seat: SeatId) -> bool {
        let control = &self.controls[id];
        control.issue().is_some()
            && control.draft.as_ref().is_some_and(|draft| {
                draft.key.seat == seat
                    && draft.phase == DraftPhase::Editing
                    && draft.scrub.is_none()
            })
    }

    fn number_press(&self, identity: PointerContact) -> Option<drag_number::Pressed> {
        let control = self.controls.get(*self.scrubs.get(&identity)?)?;
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        number
            .pressed
            .filter(|press| (press.device, press.pointer) == identity)
    }

    fn set_number_press(&mut self, id: ControlId, press: Option<drag_number::Pressed>) {
        if let Behavior::DragNumber(number) = &mut self.controls[id].behavior {
            number.pressed = press;
        }
    }

    fn start_scrub(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        press: drag_number::Pressed,
        join: Option<(TransactionId, drag_number::Scrub)>,
    ) -> bool {
        let Some(seat) = tree
            .gesture_arena()
            .sequence(press.gesture)
            .map(|sequence| sequence.seat)
        else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return false;
        };
        let step = drag_number::step(
            number,
            drag_number::Event::Press {
                press,
                group_scale_speed: join.and_then(|(_, leader)| leader.scale_speed),
            },
            control.read_view(),
        );
        let (Some(mut scrub), Some(proposal), [EffectOp::Capture(capture)]) =
            (step.changes, step.proposal, step.effects.as_slice())
        else {
            return false;
        };
        let cursor = if number.hide_scrub_cursor {
            PointerLockCursor::Hidden
        } else {
            PointerLockCursor::Visible
        };
        if join.is_none() {
            if !tree.capture_gesture_edit_pointer(press.gesture, press.candidate, *capture, cursor)
            {
                return false;
            }
            scrub.press.capture_token =
                tree.controller_capture_token_for_device(press.device, press.pointer);
        }
        if self.can_replace_rejected_draft(id, seat) {
            self.cancel_edit(tree, id, false, ChangeReason::Drag);
        }
        if self
            .begin_edit_in(
                tree,
                id,
                EditOrigin {
                    target: press.target,
                    surface,
                    seat,
                    source: press.pointer.source(),
                },
                proposal.reason,
                join.map(|(tx, _)| tx),
            )
            .is_none()
        {
            if join.is_none() {
                scrub.press.cancel(tree);
            }
            return false;
        }
        if let Some((_, leader)) = join {
            scrub.inherit_travel(leader, tree.input_modifiers());
        }
        self.preview_edit(tree, id, proposal);
        let control = &mut self.controls[id];
        if let Behavior::DragNumber(number) = &mut control.behavior {
            number.pressed = None;
        }
        if let Some(draft) = control.value_state.draft.as_mut() {
            draft.scrub = Some(scrub);
        }
        self.start_host_edit(tree, store, id);
        true
    }

    fn captured_scrub(&self, tree: &UiTree, identity: PointerContact) -> Option<NodeId> {
        let (device, pointer) = identity;
        let &id = self.scrubs.get(&identity)?;
        let control = self.controls.get(id)?;
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        let capture = tree.pointer_capture_for_device(device, pointer)?;
        let press = number
            .pressed
            .or_else(|| Some(control.draft.as_ref()?.scrub?.press))?;
        let target = press.target;
        if (press.device, press.pointer) != identity
            || tree.pointer_gesture_for_device(
                tree.interaction_root(target),
                device,
                pointer,
                capture.button,
            ) != Some(press.gesture)
            || !matches!(
                tree.gesture_arena()
                    .candidate_state(press.gesture, press.candidate),
                Some(CandidateState::Pending | CandidateState::Claimed)
            )
            || self.target(tree, capture.target) != Some((id, target))
        {
            return None;
        }
        let owner = self.part_owner(target)?;
        (owner.control == id
            && (owner.part == HANDLE || number.scrub_input && owner.part == INPUT)
            && capture.button == PointerButton::Primary
            && tree.kind(target).is_some())
        .then_some(capture.target)
    }

    fn released_scrub(
        &self,
        tree: &UiTree,
        surface: NodeId,
        contact: PointerContact,
        target: NodeId,
        gesture: Option<GestureId>,
    ) -> bool {
        let Some(&id) = self.scrubs.get(&contact) else {
            return false;
        };
        let pending = self.number_press(contact);
        let Some(press) =
            pending.or_else(|| Some(self.controls.get(id)?.draft.as_ref()?.scrub?.press))
        else {
            return false;
        };
        if gesture != Some(press.gesture) || self.target(tree, target) != Some((id, press.target)) {
            return false;
        }
        let arena = tree.gesture_arena();
        let Some(sequence) = arena.sequence(press.gesture) else {
            return false;
        };
        sequence.surface == surface
            && sequence.phase == SequencePhase::Ended
            && if pending.is_some() {
                arena
                    .winner_registration(press.gesture)
                    .is_some_and(|winner| winner.spec == GestureSpec::Tap)
            } else {
                sequence.winner == Some(press.candidate)
            }
    }

    fn route_number_key(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let (key, modifiers) = match input.event {
            InputEvent::KeyDown { stroke, .. } => (&stroke.key, stroke.modifiers),
            InputEvent::Navigate {
                direction: NavDirection::Up,
                ..
            } => (&KeyCode::Arrow(NavDirection::Up), Default::default()),
            InputEvent::Navigate {
                direction: NavDirection::Down,
                ..
            } => (&KeyCode::Arrow(NavDirection::Down), Default::default()),
            _ => return false,
        };
        if input.composing || modifiers.meta {
            return false;
        }
        let Some((id, target)) = input
            .tree
            .input_control_key()
            .and_then(|node| self.number_input(node))
        else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return false;
        };
        if !number.can_step(control) {
            return false;
        }
        let scale = drag_number::step_factor(modifiers);
        let step = |steps| drag_number::Event::Step {
            steps,
            snap: modifiers.ctrl,
        };
        let event = match key {
            KeyCode::Arrow(NavDirection::Up) => step(scale),
            KeyCode::Arrow(NavDirection::Down) => step(-scale),
            KeyCode::PageUp => step(10.0 * scale),
            KeyCode::PageDown => step(-10.0 * scale),
            KeyCode::Home => drag_number::Event::Endpoint(false),
            KeyCode::End => drag_number::Event::Endpoint(true),
            _ => return false,
        };
        let Some(proposal) = drag_number::step(number, event, control.read_view()).proposal else {
            return false;
        };
        self.commit_value_proposal(
            input.tree,
            input.store,
            id,
            EditOrigin {
                target,
                surface: input.surface,
                source: input.source(),
                seat: input.seat,
            },
            proposal,
        )
        .is_some()
    }

    fn offer_number_wheel(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        surface: NodeId,
        seat: SeatId,
        event: &InputEvent,
        options: DispatchOptions<'_>,
    ) {
        let point = match *event {
            InputEvent::Wheel { point, .. }
            | InputEvent::TrackpadScroll {
                point,
                phase: ScrollPhase::Started | ScrollPhase::Moved,
                ..
            } => point,
            _ => return,
        };
        let candidate = if self.owns(tree, store) && event.scroll_delta().is_some() {
            tree.hit_test_with(surface, point, options.hit_filter)
                .and_then(|hit| self.target(tree, hit))
                .map(|(_, target)| target)
                .filter(|&target| {
                    self.number_wheel_proposal(tree, store, surface, seat, event, target)
                        .is_some()
                })
        } else {
            None
        };
        tree.set_number_wheel_candidate(surface, candidate);
    }

    fn number_wheel_proposal(
        &self,
        tree: &UiTree,
        store: &DataStore,
        surface: NodeId,
        seat: SeatId,
        event: &InputEvent,
        target: NodeId,
    ) -> Option<(ControlId, EditProposal)> {
        let modifiers = match *event {
            InputEvent::Wheel { modifiers, .. } | InputEvent::TrackpadScroll { modifiers, .. } => {
                modifiers
            }
            _ => return None,
        };
        let [horizontal, vertical] = event.scroll_delta()?;
        if vertical.abs() <= horizontal.abs()
            || matches!(event, InputEvent::TrackpadScroll { .. })
                && (modifiers.ctrl || modifiers.shift)
        {
            return None;
        }
        let id = self
            .control(target)
            .or_else(|| Some(self.part_owner(target)?.control))?;
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        let input = control.part(INPUT)?;
        if !(number.wheel_adjust || modifiers.shortcut() || modifiers.shift)
            || number.wheel_focus_required && tree.focused_for_seat(seat) != Some(input)
            || control.draft_phase().is_some()
            || number.pressed.is_some()
            || control.port.is_secret(store)
            || tree.marked_range_utf16(input).is_some()
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Edit)
        {
            return None;
        }
        let wheel = drag_number::Event::Wheel {
            steps: -f64::from(vertical.signum()),
            modifiers,
        };
        drag_number::step(number, wheel, control.read_view())
            .proposal
            .filter(|proposal| control.accepts_edit(&proposal.value))
            .map(|proposal| (id, proposal))
    }

    fn commit_number_wheel(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        event: &InputEvent,
        target: NodeId,
    ) {
        let Some((id, proposal)) =
            self.number_wheel_proposal(tree, store, surface, seat, event, target)
        else {
            return;
        };
        let source = input_source(tree, seat, event);
        self.commit_value_proposal(
            tree,
            store,
            id,
            EditOrigin {
                target,
                surface,
                source,
                seat,
            },
            proposal,
        );
    }

    fn finish_scrub(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        identity: PointerContact,
        submit: bool,
        reason: ChangeReason,
    ) -> bool {
        let Some(id) = self.scrubs.remove(&identity) else {
            return false;
        };
        if let Some(group) = self.scrub_groups.remove(&identity) {
            let submit = submit
                && self.controls.get(id).is_some_and(|control| {
                    self.valid_scrub_group(tree, tree.interaction_root(control.root), &group)
                });
            self.release_scrub_group(tree, &group);
            if !submit || !self.submit_scrub_group(tree, store, &group.members) {
                for id in group.members {
                    if self.controls.contains_key(id) {
                        self.cancel_edit(tree, id, false, reason);
                        self.project(tree, id);
                    }
                }
            }
            return true;
        }
        if !self.controls.contains_key(id) {
            return false;
        }
        if let Behavior::DragNumber(number) = &mut self.controls[id].behavior
            && let Some(press) = number.pressed.take()
        {
            press.cancel(tree);
            if submit
                && tree.pointer_device_seat(press.device) == SeatId::PRIMARY
                && let Some(input) = self.controls[id].part(INPUT)
                && tree.set_focus_for_seat(tree.interaction_root(input), SeatId::PRIMARY, input)
            {
                tree.set_text_editing(input, true);
                if self.controls[id].part(HANDLE) == Some(press.target)
                    && let Some(edit) = tree.text_edit(input)
                {
                    let end = edit.draft().encode_utf16().count();
                    let _ = tree.set_text_selection_utf16(input, [0, end]);
                }
            }
            return submit || !matches!(identity.1, PointerId::Touch(_));
        }
        if let Some(draft) = self.controls[id].draft.as_mut()
            && let Some(scrub) = draft.scrub.take()
        {
            scrub.press.cancel(tree);
        }
        let submitted = submit && self.submit(tree, store, id).is_some();
        if !submitted {
            self.cancel_edit(
                tree,
                id,
                false,
                if submit {
                    ChangeReason::Programmatic
                } else {
                    reason
                },
            );
            self.project(tree, id);
        }
        true
    }

    fn release_scrub_group(&mut self, tree: &mut UiTree, group: &ScrubGroup) {
        for &id in &group.members {
            if let Some(draft) = self
                .controls
                .get_mut(id)
                .and_then(|state| state.draft.as_mut())
            {
                if id == group.members[0]
                    && let Some(scrub) = draft.scrub
                {
                    scrub.press.cancel(tree);
                }
                draft.scrub = None;
            }
        }
    }

    pub(super) fn cancel_scrub_group_for(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        reason: ChangeReason,
    ) {
        let identity = self.controls.get(id).and_then(|control| {
            let press = control.draft.as_ref()?.scrub?.press;
            Some((press.device, press.pointer))
        });
        let Some(identity) = identity else {
            return;
        };
        let Some(group) = self.scrub_groups.remove(&identity) else {
            return;
        };
        self.scrubs.remove(&identity);
        self.release_scrub_group(tree, &group);
        for peer in group.members.into_iter().filter(|&peer| peer != id) {
            if self.controls.contains_key(peer) {
                self.cancel_edit(tree, peer, false, reason);
                self.project(tree, peer);
            }
        }
    }

    fn number_text_pending(&self, id: ControlId, seat: SeatId) -> bool {
        self.controls[id].draft.as_ref().is_some_and(|draft| {
            draft.key.seat == seat
                && draft.scrub.is_none()
                && draft.text.is_some()
                && draft.phase == DraftPhase::Editing
        })
    }

    fn end_blurred_number_edit(&mut self, tree: &mut UiTree, id: ControlId, seat: SeatId) {
        if self.number_text_pending(id, seat) {
            let issue = self.controls[id].value_state.issue.take();
            self.cancel_edit(tree, id, false, ChangeReason::Blur);
            self.controls[id].value_state.issue = issue;
            self.project(tree, id);
        }
    }

    pub(super) fn sync_number_edit(&mut self, tree: &mut UiTree, id: ControlId) {
        self.sync_number_step_hold(tree, id);
        let control = &self.controls[id];
        if let Behavior::DragNumber(number) = &control.behavior {
            let press = number.pressed;
            let pointers: smallvec::SmallVec<[_; 2]> = self
                .scrubs
                .iter()
                .filter_map(|(&pointer, &owner)| {
                    (owner == id
                        && control
                            .draft
                            .as_ref()
                            .and_then(|draft| draft.scrub)
                            .is_none())
                    .then_some(pointer)
                })
                .filter(|&pointer| {
                    press.is_none_or(|press| {
                        self.captured_scrub(tree, pointer).is_none()
                            || !control.writable()
                            || !tree.can_interact_for_seat(
                                tree.interaction_root(press.target),
                                tree.pointer_device_seat(press.device),
                                press.target,
                                Interaction::Edit,
                            )
                    })
                })
                .collect();
            for pointer in pointers {
                self.scrubs.remove(&pointer);
                if let Some(press) = press.filter(|press| (press.device, press.pointer) == pointer)
                {
                    press.cancel(tree);
                }
                if let Behavior::DragNumber(number) = &mut self.controls[id].behavior {
                    number.pressed = None;
                }
            }
        }
        let control = &self.controls[id];
        let editor = control.part(INPUT);
        let Some(draft) = control
            .draft
            .as_ref()
            .filter(|draft| draft.phase == DraftPhase::Editing)
        else {
            return;
        };
        let surface = tree.interaction_root(editor.unwrap_or(control.root));
        let seat = draft.key.seat;
        let text_blurred = editor.is_some_and(|editor| {
            self.number_text_pending(id, seat)
                && (tree.focused_for_seat(seat) != Some(editor) || !tree.window_has_focus(surface))
        });
        let editor_blocked = editor.is_some_and(|editor| {
            !tree.can_interact_for_seat(surface, seat, editor, Interaction::Edit)
        });
        if text_blurred && matches!(control.issue(), Some(WriteIssue::Rejected(_))) {
            self.end_blurred_number_edit(tree, id, seat);
        } else if !control.writable()
            || editor_blocked
            || draft.scrub.is_some_and(|scrub| {
                self.captured_scrub(tree, (scrub.press.device, scrub.press.pointer))
                    .is_none()
                    || !tree.can_interact_for_seat(
                        surface,
                        seat,
                        scrub.press.target,
                        Interaction::Edit,
                    )
            })
            || text_blurred
        {
            self.cancel_edit(tree, id, false, ChangeReason::CaptureLost);
            self.project(tree, id);
        }
    }
}

// Intersect a coalesced motion segment with a control's border box. Sampling
// inside the intersection lets the normal hit test check clips and overlays.
pub(super) fn pointer_segment_crossing(
    bounds: Rect,
    from: [f32; 2],
    to: [f32; 2],
) -> Option<(f32, [f32; 2])> {
    let mut enter = 0.0_f32;
    let mut exit = 1.0_f32;
    let delta = [to[0] - from[0], to[1] - from[1]];
    for (axis, start, end) in [
        (0, bounds.x, bounds.x + bounds.width),
        (1, bounds.y, bounds.y + bounds.height),
    ] {
        if delta[axis] == 0.0 {
            if !(start..=end).contains(&from[axis]) {
                return None;
            }
        } else {
            let a = (start - from[axis]) / delta[axis];
            let b = (end - from[axis]) / delta[axis];
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
        }
    }
    let fraction = (enter + exit) * 0.5;
    (enter < exit).then(|| {
        (
            enter,
            std::array::from_fn(|axis| from[axis] + fraction * delta[axis]),
        )
    })
}
