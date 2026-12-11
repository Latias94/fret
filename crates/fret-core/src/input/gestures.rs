use std::time::Duration;

use smallvec::SmallVec;

use super::{
    Capture, EventKind, GestureCollection, InputDeviceId, Modifiers, PointerButton, PointerId,
    Press, ScrollPhase, ScrollSample,
    arena::{
        ArenaCandidateId, GestureAdmissionError, GestureArena, GestureDelivery, GestureEvents,
        GestureId, GestureRegistration, GestureSpec, OwnerStamp, PointerSequenceKey, SequencePhase,
    },
    take_by,
};
use crate::{
    DirtyFlags, NodeId, SeatId, UiTree, WakeDemand, WakeReason,
    behaviors::{Interaction, wake::ScopedWakeLease},
};

const CLICK_WINDOW: f64 = 0.5;
const TOUCH_HIGHLIGHT_DELAY_NS: u64 = 60_000_000;

#[derive(Debug, Default)]
pub(super) struct GestureClock {
    now: f64,
    frame_sample: f64,
    advanced_ns: u64,
    clicks: SmallVec<[Click; 4]>,
    modifiers: Modifiers,
    inactive_windows: SmallVec<[NodeId; 2]>,
    touch_highlights: SmallVec<[TouchHighlight; 2]>,
    touch_pan_axes: SmallVec<[(GestureId, [bool; 2]); 2]>,
}

#[derive(Debug)]
struct TouchHighlight {
    device: InputDeviceId,
    pointer: PointerId,
    deadline: u64,
    host_clock: bool,
    _wake: ScopedWakeLease,
}

#[derive(Debug, Clone, Copy)]
struct Click {
    at: f64,
    surface: NodeId,
    device: InputDeviceId,
    pointer: PointerId,
    button: PointerButton,
    press: Press,
}

impl GestureClock {
    pub(super) fn remove_node(&mut self, id: NodeId) {
        self.inactive_windows.retain(|window| *window != id);
        self.clicks
            .retain(|click| click.surface != id && click.press.owner != id);
    }
}

/// The registration window of a routed primary pointer press.
pub struct GestureCollector<'a> {
    tree: &'a mut UiTree,
    gesture: GestureId,
    target: NodeId,
}

impl std::fmt::Debug for GestureCollector<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GestureCollector")
            .field("gesture", &self.gesture)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl GestureCollector<'_> {
    /// Borrows the retained tree for candidate admission and geometry queries.
    pub fn tree(&self) -> &UiTree {
        self.tree
    }

    /// Returns the opened arena sequence that receives registrations.
    pub fn gesture(&self) -> GestureId {
        self.gesture
    }

    /// Returns the routed hit target of the initiating press.
    pub fn target(&self) -> NodeId {
        self.target
    }

    /// Registers a candidate while the collection window is open. Returns the admission
    /// error if the owner is ineligible or the arena cannot admit it.
    pub fn register(
        &mut self,
        candidate: GestureRegistration,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        self.tree
            .register_gesture_candidate(self.gesture, candidate)
    }

    /// Registers a hold with the control's own maximum surface excursion.
    pub fn register_hold(
        &mut self,
        owner: OwnerStamp,
        depth: usize,
        min_duration_ms: u64,
        max_excursion: f32,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let candidate = self.register(GestureRegistration {
            owner,
            spec: GestureSpec::Hold { min_duration_ms },
            depth,
            immediate: false,
            strict_tap: false,
        })?;
        self.tree
            .input
            .arena
            .set_hold_slop(self.gesture, candidate, max_excursion.max(0.0));
        Ok(candidate)
    }
}

impl UiTree {
    pub(super) fn input_time_ns(&self) -> u64 {
        ((self.input_time() * 1e9) as u64).max(self.input.gestures.advanced_ns)
    }

    /// Collects candidates for one host-identified press. Seal the sequence before routing moves.
    pub fn begin_pointer_sequence(
        &mut self,
        root: NodeId,
        seat: SeatId,
        key: PointerSequenceKey,
        down: [f32; 2],
        time_ns: u64,
    ) -> Result<GestureId, GestureAdmissionError> {
        if !self.is_available(root) {
            return Err(GestureAdmissionError::Unavailable);
        }
        let slop = self.tap_slop(key.pointer);
        self.input.arena.begin(key, seat, root, down, time_ns, slop)
    }

    /// Registers a live occupant on the sequence's surface during candidate collection.
    pub fn register_gesture_candidate(
        &mut self,
        id: GestureId,
        candidate: GestureRegistration,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        self.gesture_registration_surface(id, candidate.owner)?;
        self.input.arena.register(id, candidate)
    }

    /// Identifies the sequence opened by ordinary pointer dispatch for this press.
    pub fn pointer_gesture(
        &self,
        surface: NodeId,
        pointer: PointerId,
        button: super::PointerButton,
    ) -> Option<GestureId> {
        self.input.arena.legacy_id(surface, pointer, button)
    }

    /// Identifies an arena sequence opened by dispatch for a specific physical device.
    pub fn pointer_gesture_for_device(
        &self,
        surface: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<GestureId> {
        self.input
            .arena
            .legacy_id_for(surface, device, pointer, button)
    }

    /// Registers a controller during collection or immediately after a dispatched press.
    /// A sampled, resolved, or cancelled sequence is closed to controller registrations.
    pub fn register_control_gesture_candidate(
        &mut self,
        id: GestureId,
        owner: OwnerStamp,
        spec: GestureSpec,
        immediate: bool,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let surface = self.gesture_registration_surface(id, owner)?;
        let depth = self.routed_ancestors(surface, owner.node).count();
        let (candidate, reseal) = self.input.arena.register_control(
            id,
            GestureRegistration {
                owner,
                spec,
                depth,
                immediate,
                strict_tap: spec == GestureSpec::Tap,
            },
        )?;
        if reseal {
            let _ = self.seal_pointer_sequence(id);
        }
        if !immediate
            && matches!(spec, GestureSpec::AxisDrag { .. })
            && self.input.arena.is_legacy(id)
            && let Some(sequence) = self.input.arena.sequence(id)
            && matches!(sequence.key.pointer, PointerId::Touch(_))
            && !self.input.arena.has_scroll_candidate(id)
            && let Some(capture) = self.capture_for(sequence.key.device, sequence.key.pointer)
        {
            // An editor normally reserves touch for selection. Its axis drag shares
            // the same press with ancestor pans so cross-axis motion can scroll.
            self.collect_scroll_gestures(id, surface, sequence.seat, capture.spec.target);
        }
        Ok(candidate)
    }

    fn gesture_registration_surface(
        &self,
        id: GestureId,
        owner: OwnerStamp,
    ) -> Result<NodeId, GestureAdmissionError> {
        let sequence = self
            .input
            .arena
            .sequence(id)
            .ok_or(GestureAdmissionError::Unavailable)?;
        if self.occupant_epoch(owner.node) != Some(owner.occupant)
            || self.input_route_policy_for_seat(sequence.surface, sequence.seat, owner.node)
                == crate::InputRoutePolicy::EngineOnly
            || !self.can_interact_for_seat(
                sequence.surface,
                sequence.seat,
                owner.node,
                Interaction::Pointer,
            )
        {
            return Err(GestureAdmissionError::Unavailable);
        }
        Ok(sequence.surface)
    }

    /// Closes registration, validates live candidates, and returns any events emitted on seal.
    pub fn seal_pointer_sequence(&mut self, id: GestureId) -> GestureEvents {
        let mut events = self.validate_gesture(id);
        let sealed = self.input.arena.seal(id);
        self.publish_gesture_events(&sealed, [0.0; 2]);
        events.extend(sealed);
        events
    }

    /// Advances one physical sequence. Supply every point of a coalesced path in order.
    pub fn advance_pointer_sequence(
        &mut self,
        key: PointerSequenceKey,
        point: [f32; 2],
        time_ns: u64,
    ) -> GestureEvents {
        self.input
            .arena
            .active_id(key)
            .map_or_else(GestureEvents::new, |id| {
                self.advance_gesture(id, point, time_ns)
            })
    }

    pub(super) fn advance_gesture(
        &mut self,
        id: GestureId,
        point: [f32; 2],
        time_ns: u64,
    ) -> GestureEvents {
        let mut events = self.validate_gesture(id);
        let Some(sequence) = self.input.arena.sequence(id).copied() else {
            return events;
        };
        let foreign_transfer = self
            .input
            .arena
            .transfer(id)
            .is_some_and(|transfer| transfer.session.origin().tree != self.id());
        let mut arena = std::mem::take(&mut self.input.arena);
        let advanced = arena.advance(id, point, time_ns, |owner, from, to| {
            if foreign_transfer {
                return Some([to[0] - from[0], to[1] - from[1]]);
            }
            let space = self.node_to_surface(owner.node)?;
            let [x, y] = space.unproject(from)?;
            let [u, v] = space.unproject(to)?;
            let delta = [u - x, v - y];
            let roundoff = f32::EPSILON * delta[0].abs().max(delta[1].abs());
            Some(delta.map(|step| if step.abs() <= roundoff { 0.0 } else { step }))
        });
        self.input.arena = arena;
        let last = self
            .input
            .arena
            .sequence(id)
            .map_or(sequence.last, |sequence| sequence.last);
        self.publish_gesture_events(
            &advanced,
            [sequence.last[0] - last[0], sequence.last[1] - last[1]],
        );
        events.extend(advanced);
        events
    }

    /// Settles a press without offering a drop. Route a transfer release through
    /// [`Self::dispatch_transfer_drag`] to deliver its drop.
    pub fn end_pointer_sequence(
        &mut self,
        key: PointerSequenceKey,
        point: [f32; 2],
        time_ns: u64,
        allow_tap: bool,
    ) -> GestureEvents {
        let Some(id) = self.input.arena.active_id(key) else {
            return GestureEvents::new();
        };
        if self.input.arena.transfer(id).is_some() {
            self.cancel_gesture(id)
        } else {
            self.release_gesture(id, point, time_ns, allow_tap)
        }
    }

    pub(super) fn release_gesture(
        &mut self,
        id: GestureId,
        point: [f32; 2],
        time_ns: u64,
        allow_tap: bool,
    ) -> GestureEvents {
        let mut events = self.validate_gesture(id);
        let released = self.input.arena.release(id, point, time_ns, allow_tap);
        self.publish_gesture_events(&released, [0.0; 2]);
        self.forget_touch_pan_axes(id);
        self.retire_edge_scroll_gesture(id);
        events.extend(released);
        events
    }

    fn validate_gesture(&mut self, id: GestureId) -> GestureEvents {
        self.revoke_gesture_candidates(id, |tree, sequence, _, candidate, foreign, attached| {
            let owner = candidate.owner;
            tree.is_available(sequence.surface)
                && (foreign
                    || tree.occupant_epoch(owner.node) == Some(owner.occupant)
                        && tree.input_route_policy_for_seat(
                            sequence.surface,
                            sequence.seat,
                            owner.node,
                        ) != crate::InputRoutePolicy::EngineOnly
                        && tree.can_interact_for_seat(
                            sequence.surface,
                            sequence.seat,
                            owner.node,
                            Interaction::Pointer,
                        ))
                && match candidate.spec {
                    GestureSpec::TransferDrag { kind, .. } => {
                        attached || tree.transfer_candidate_live(owner, kind)
                    }
                    _ => true,
                }
        })
    }

    /// Advances a locked pointer with relative surface-logical movement.
    pub fn advance_pointer_sequence_relative(
        &mut self,
        key: PointerSequenceKey,
        delta: [f32; 2],
        time_ns: u64,
    ) -> GestureEvents {
        self.input
            .arena
            .active_id(key)
            .map_or_else(GestureEvents::new, |id| {
                self.advance_gesture_relative(id, delta, time_ns)
            })
    }

    pub(super) fn advance_gesture_relative(
        &mut self,
        id: GestureId,
        delta: [f32; 2],
        time_ns: u64,
    ) -> GestureEvents {
        let Some(sequence) = self.input.arena.sequence(id) else {
            return GestureEvents::new();
        };
        let point = [sequence.last[0] + delta[0], sequence.last[1] + delta[1]];
        self.advance_gesture(id, point, time_ns)
    }

    /// Earliest pending Hold deadline, in the input adapter's monotonic nanoseconds.
    pub fn next_gesture_deadline(&self) -> Option<u64> {
        self.input
            .arena
            .hold_deadlines()
            .map(|(_, deadline)| deadline)
            .min()
    }

    /// Whether the caret/input clock needs a fresh host sample before settling a delayed press.
    #[doc(hidden)]
    pub fn has_pending_touch_highlight(&self) -> bool {
        !self.input.gestures.touch_highlights.is_empty()
    }

    /// Resolves due Hold candidates even when no pointer movement arrives.
    pub fn advance_gestures(&mut self, time_ns: u64) -> GestureEvents {
        let time_ns = time_ns.max(self.input_time_ns());
        self.input.gestures.advanced_ns = time_ns;
        self.input.gestures.now = self.input_time().max(time_ns as f64 / 1e9);
        self.settle_touch_highlights();
        let due: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .hold_deadlines()
            .filter_map(|(id, deadline)| (deadline <= time_ns).then_some(id))
            .collect();
        let mut events = GestureEvents::new();
        for id in due {
            if let Some(sequence) = self.input.arena.sequence(id) {
                events.extend(self.advance_gesture(id, sequence.last, time_ns));
            }
        }
        events
    }

    /// Withdraws one registration while preserving any competing candidates on the press.
    pub fn cancel_gesture_candidate(&mut self, id: GestureId, candidate: ArenaCandidateId) {
        let _ = self.revoke_gesture_candidates(id, |_, _, index, _, _, _| index != candidate);
    }

    fn revoke_gesture_candidates(
        &mut self,
        id: GestureId,
        valid: impl Fn(
            &Self,
            &super::arena::PointerSequence,
            ArenaCandidateId,
            GestureRegistration,
            bool,
            bool,
        ) -> bool,
    ) -> GestureEvents {
        let Some(sequence) = self.input.arena.sequence(id).copied() else {
            return GestureEvents::new();
        };
        let transfer = self.input.arena.transfer(id);
        let attached = transfer.is_some();
        let foreign = transfer.is_some_and(|transfer| transfer.session.origin().tree != self.id());
        let live = transfer.is_none_or(|transfer| transfer.session.is_live());
        let mut arena = std::mem::take(&mut self.input.arena);
        let events = arena.revoke_invalid(id, |index, candidate| {
            live && valid(self, &sequence, index, candidate, foreign, attached)
        });
        self.input.arena = arena;
        self.publish_gesture_events(&events, [0.0; 2]);
        if self
            .input
            .arena
            .sequence(id)
            .is_some_and(|sequence| sequence.phase == SequencePhase::Cancelled)
        {
            self.forget_touch_pan_axes(id);
            self.retire_edge_scroll_gesture(id);
            self.cancel_transfer(id);
        }
        events
    }

    /// Cancels the live sequence for this physical press and returns the resulting events.
    pub fn cancel_pointer_sequence(&mut self, key: PointerSequenceKey) -> GestureEvents {
        self.input
            .arena
            .active_id(key)
            .map_or_else(GestureEvents::new, |id| self.cancel_gesture(id))
    }

    /// Revokes gestures that belong to this exact occupant and retires its drag and scroll state.
    /// Returns the number of gesture sequences affected.
    pub fn cancel_gestures_for_occupant(&mut self, occupant: crate::OccupantId) -> usize {
        if occupant.tree != self.id() {
            return 0;
        }
        let cancelled = self.revoke_gestures_where(|_, _, owner, foreign| {
            !foreign && owner.node == occupant.node && owner.occupant == occupant.epoch
        });
        self.retire_drag_occupant(occupant);
        self.retire_scroll_occupant(occupant);
        cancelled
    }

    /// Retires sequences presented on the removed surface and revokes candidates on removed nodes.
    pub fn cancel_gestures_for_node(&mut self, node: NodeId, subtree: bool) -> usize {
        let matches =
            |tree: &Self, target| target == node || subtree && tree.is_within(target, node);
        let cancelled =
            self.cancel_sequences_where(|tree, _, sequence| matches(tree, sequence.surface));
        cancelled
            + self.revoke_gestures_where(|tree, _, owner, foreign| {
                !foreign && matches(tree, owner.node)
            })
    }

    /// Revokes candidates blocked by current interaction policy, or cancels all sequences
    /// on an unavailable surface. Returns the number of sequences affected.
    pub fn cancel_blocked_gestures(&mut self, surface: NodeId) -> usize {
        if !self.is_available(surface) {
            return self.cancel_sequences_where(|_, _, sequence| sequence.surface == surface);
        }
        self.revoke_gestures_where(|tree, sequence, owner, foreign| {
            sequence.surface == surface
                && !foreign
                && !tree.can_interact_for_seat(
                    surface,
                    sequence.seat,
                    owner.node,
                    Interaction::Pointer,
                )
        })
    }

    pub(super) fn cancel_gesture(&mut self, id: GestureId) -> GestureEvents {
        let events = self.input.arena.cancel(id);
        self.publish_gesture_events(&events, [0.0; 2]);
        self.forget_touch_pan_axes(id);
        self.retire_edge_scroll_gesture(id);
        if !events.is_empty() {
            self.cancel_transfer(id);
        }
        events
    }

    pub(super) fn revoke_gestures_where(
        &mut self,
        matches: impl Fn(&Self, &super::arena::PointerSequence, OwnerStamp, bool) -> bool,
    ) -> usize {
        let ids = self.input.arena.matching(|id, sequence, owner| {
            let foreign = self
                .input
                .arena
                .transfer(id)
                .is_some_and(|transfer| transfer.session.origin().tree != self.id());
            matches(self, sequence, owner, foreign)
        });
        for &id in &ids {
            let _ =
                self.revoke_gesture_candidates(id, |tree, sequence, _, candidate, foreign, _| {
                    !matches(tree, sequence, candidate.owner, foreign)
                });
        }
        ids.len()
    }

    pub(super) fn cancel_sequences_where(
        &mut self,
        matches: impl Fn(&Self, GestureId, &super::arena::PointerSequence) -> bool,
    ) -> usize {
        let ids: SmallVec<[_; GestureArena::MAX_SEQUENCES]> = self
            .input
            .arena
            .active_sequences()
            .filter_map(|(id, sequence)| matches(self, id, sequence).then_some(id))
            .collect();
        for &id in &ids {
            let _ = self.cancel_gesture(id);
        }
        ids.len()
    }

    /// Uses peak excursion to reject taps on this occupant after moving outside tap slop.
    pub fn set_strict_pointer_tap(&mut self, node: NodeId, strict: bool) {
        let epoch = strict.then(|| self.occupant_epoch(node)).flatten();
        crate::tree::update_sparse(&mut self.input.arena.strict_taps, node, epoch);
    }

    pub(super) fn install_pointer_gestures(
        &mut self,
        capture: Capture,
        point: [f32; 2],
        collector: Option<&mut GestureCollection<'_>>,
    ) -> bool {
        let root = capture.surface;
        let device = capture.device;
        let pointer = capture.spec.id;
        let button = capture.spec.button;
        if let Some(old) = self
            .input
            .arena
            .legacy_id_for(root, device, pointer, button)
        {
            let _ = self.cancel_gesture(old);
        }
        let sequence = self
            .input
            .buttons
            .iter()
            .find(|press| press.device == device && press.key == (pointer, button))
            .and_then(|press| press.sequence);
        let seat = capture.seat.seat;
        let Ok(id) = self.input.arena.begin_legacy(
            (root, seat),
            (device, pointer, button),
            point,
            self.input_time_ns(),
            self.tap_slop(pointer),
            sequence,
        ) else {
            return false;
        };
        let target = capture.spec.target;
        let depth = self.routed_ancestors(root, target).count();
        if let Some(press) = capture.press
            && let Some(occupant) = self.occupant_epoch(press.owner)
        {
            let _ = self.input.arena.register(
                id,
                GestureRegistration {
                    owner: OwnerStamp {
                        node: press.owner,
                        occupant,
                        registration_gen: 0,
                    },
                    spec: GestureSpec::Tap,
                    depth,
                    immediate: false,
                    strict_tap: matches!(pointer, PointerId::Pen(_))
                        || self.input.arena.strict_taps.get(press.owner) == Some(&occupant),
                },
            );
        }
        let transfer = (capture.press.is_some() && !capture.spec.pointer_lock)
            .then(|| self.transfer_gesture_candidate(root, target, pointer, depth))
            .flatten();
        if let Some(transfer) = transfer {
            let _ = self.input.arena.register(id, transfer);
        }
        if matches!(pointer, PointerId::Touch(_))
            && (capture.touch_scroll.is_some()
                || !self
                    .routed_ancestors(root, target)
                    .take_while(|&node| !self.styles.flags[node].scrolls())
                    .any(|node| {
                        self.selection_edit(node).is_some()
                            || self.drag_source(node).is_some()
                            || self
                                .input
                                .nodes
                                .get(node)
                                .is_some_and(|input| input.touch_drag)
                    }))
        {
            self.collect_scroll_gestures(id, root, seat, target);
        }
        if self.input.arena.has_scroll_candidate(id) {
            self.defer_touch_highlight(capture);
        }
        self.set_capture_for(device, pointer, Some(capture));
        if let Some(collect) = collector {
            collect(&mut GestureCollector {
                tree: self,
                gesture: id,
                target,
            });
        }
        let _ = self.seal_pointer_sequence(id);
        true
    }

    fn collect_scroll_gestures(
        &mut self,
        id: GestureId,
        root: NodeId,
        seat: SeatId,
        target: NodeId,
    ) {
        let allowed = self
            .routed_ancestors(root, target)
            .fold([true; 2], |axes, node| {
                let local = self
                    .styles
                    .touch_action(node)
                    .copied()
                    .unwrap_or_default()
                    .pan_axes();
                [axes[0] && local[0], axes[1] && local[1]]
            });
        if allowed == [false; 2] {
            return;
        }
        let mut node = Some(target);
        let mut depth = self.routed_ancestors(root, target).count();
        while let Some(scroller) = node {
            let limits = self.scroll_limit(scroller);
            let [horizontal, vertical] =
                std::array::from_fn(|axis| allowed[axis] && limits[axis] != 0.0);
            if (horizontal || vertical)
                && self.can_interact_for_seat(root, seat, scroller, Interaction::Pointer)
                && let Some(occupant) = self.occupant_epoch(scroller)
                && self
                    .input
                    .arena
                    .register_control(
                        id,
                        GestureRegistration {
                            owner: OwnerStamp {
                                node: scroller,
                                occupant,
                                registration_gen: 0,
                            },
                            spec: GestureSpec::ScrollPan {
                                horizontal,
                                vertical,
                            },
                            depth,
                            immediate: false,
                            strict_tap: false,
                        },
                    )
                    .is_err()
            {
                break;
            }
            if self.scroll_chain_boundary(root, scroller) {
                break;
            }
            node = self.route_parent(scroller);
            depth = depth.saturating_sub(1);
        }
        if allowed != [true; 2] && self.input.arena.has_scroll_candidate(id) {
            self.input.gestures.touch_pan_axes.push((id, allowed));
        }
    }

    fn forget_touch_pan_axes(&mut self, id: GestureId) {
        self.input
            .gestures
            .touch_pan_axes
            .retain(|(gesture, _)| *gesture != id);
    }

    fn touch_pan_delta(&self, id: GestureId, delta: [f32; 2]) -> [f32; 2] {
        self.input
            .gestures
            .touch_pan_axes
            .iter()
            .find(|&&(gesture, _)| gesture == id)
            .map_or(delta, |&(_, axes)| {
                std::array::from_fn(|axis| if axes[axis] { delta[axis] } else { 0.0 })
            })
    }

    fn defer_touch_highlight(&mut self, capture: Capture) {
        let Some(owner) = capture
            .press
            .and_then(|press| self.occupant_id(press.owner))
        else {
            return;
        };
        let (now, elapsed) = self.frame_monotonic_ns.map_or_else(
            || {
                let now = self.input_time_ns();
                (now, Some(Duration::from_nanos(now)))
            },
            |now| (now, None),
        );
        let deadline = now.saturating_add(TOUCH_HIGHLIGHT_DELAY_NS);
        let demand = WakeDemand::OneShotDeadline {
            deadline_ns: deadline,
        };
        if let Some(wake) = self.register_scoped_wake(
            capture.surface,
            owner,
            WakeReason::PointerWork,
            demand,
            elapsed,
        ) {
            self.input.gestures.touch_highlights.push(TouchHighlight {
                device: capture.device,
                pointer: capture.spec.id,
                deadline,
                host_clock: elapsed.is_none(),
                _wake: wake,
            });
        }
    }

    pub(super) fn touch_highlight_pending(&self, capture: Capture) -> bool {
        self.input
            .gestures
            .touch_highlights
            .iter()
            .any(|pending| (pending.device, pending.pointer) == (capture.device, capture.spec.id))
    }

    pub(super) fn clear_touch_highlight(&mut self, device: InputDeviceId, pointer: PointerId) {
        self.input
            .gestures
            .touch_highlights
            .retain(|pending| (pending.device, pending.pointer) != (device, pointer));
    }

    fn settle_touch_highlights(&mut self) -> bool {
        let elapsed = self.input_time_ns();
        let host = self.frame_monotonic_ns;
        let due = |pending: &TouchHighlight| {
            let now = if pending.host_clock {
                host.unwrap_or(elapsed)
            } else {
                elapsed
            };
            pending.deadline <= now
        };
        let mut changed = false;
        while let Some(pending) = take_by(&mut self.input.gestures.touch_highlights, due) {
            if let Some(capture) = self.capture_for(pending.device, pending.pointer) {
                self.refresh_press_path(capture);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn publish_gesture_events(
        &mut self,
        events: &[super::arena::GestureEvent],
        surface_delta: [f32; 2],
    ) {
        use GestureDelivery::{Begin, Cancel, End, SuppressClick, Update};
        let mut cancelled_touch_owners = SmallVec::<[_; 4]>::new();
        for event in events {
            let Some(sequence) = self.input.arena.sequence(event.gesture).copied() else {
                continue;
            };
            let pointer = sequence.key.pointer;
            let pan = matches!(event.spec, GestureSpec::ScrollPan { .. });
            let source = sequence.key.scroll_source();
            if matches!(event.delivery, Begin { .. }) {
                self.record_diagnostic(crate::FrameDiagnosticRecord::GestureClaim {
                    key: sequence.key,
                    gesture: event.gesture,
                    candidate: event.candidate,
                });
            }
            match event.delivery {
                Cancel => {
                    if pan {
                        self.cancel_touch_pan(sequence.surface, source);
                    }
                    if let Some(capture) = self.capture_for(sequence.key.device, pointer)
                        && capture.mode
                            == super::CaptureMode::GestureEdit(event.gesture, event.candidate)
                    {
                        if sequence
                            .winner
                            .is_some_and(|winner| winner != event.candidate)
                        {
                            self.set_capture_for(sequence.key.device, pointer, None);
                        } else {
                            let _ = self.release_pointer_capture_for_device(
                                sequence.key.device,
                                pointer,
                                capture.spec.target,
                            );
                        }
                    }
                    let touch_lease = matches!(pointer, PointerId::Touch(_))
                        && self.input.arena.is_legacy(event.gesture);
                    let owner = (event.gesture, event.owner.node);
                    if (!touch_lease || !cancelled_touch_owners.contains(&owner))
                        && self.occupant_epoch(event.owner.node) == Some(event.owner.occupant)
                        && self
                            .input
                            .arena
                            .transfer(event.gesture)
                            .is_none_or(|transfer| transfer.session.origin().tree == self.id())
                    {
                        if touch_lease {
                            cancelled_touch_owners.push(owner);
                        }
                        self.with_input_origin(sequence.surface, sequence.seat, |tree| {
                            let _ = tree.trigger(
                                event.owner.node,
                                &EventKind::Cancel,
                                pointer.source(),
                            );
                        });
                    }
                }
                SuppressClick => {
                    self.clear_gesture_press(event.gesture, sequence);
                    self.break_pointer_clicks(
                        sequence.surface,
                        sequence.key.device,
                        pointer,
                        Some(sequence.key.button),
                    );
                }
                Begin { .. } if matches!(event.spec, GestureSpec::TransferDrag { .. }) => {
                    self.start_transfer(event.gesture, sequence, event.owner);
                }
                Begin { .. } if pan => self.start_touch_pan(
                    sequence.surface,
                    event.owner.node,
                    ScrollSample {
                        source,
                        phase: ScrollPhase::Started,
                        delta: self.touch_pan_delta(
                            event.gesture,
                            [
                                sequence.down[0] - sequence.last[0],
                                sequence.down[1] - sequence.last[1],
                            ],
                        ),
                        point: sequence.last,
                        time_ns: sequence.time_ns,
                    },
                ),
                Update { .. } if pan => self.move_touch_pan(
                    sequence.surface,
                    ScrollSample {
                        source,
                        phase: ScrollPhase::Moved,
                        delta: self.touch_pan_delta(event.gesture, surface_delta),
                        point: sequence.last,
                        time_ns: sequence.time_ns,
                    },
                ),
                End if pan => self.finish_touch_pan(sequence.surface, source, sequence.time_ns),
                _ => {}
            }
        }
    }

    fn clear_gesture_press(&mut self, id: GestureId, sequence: super::arena::PointerSequence) {
        let key = sequence.key;
        if self.input.arena.is_legacy(id)
            && let Some(mut capture) = self.capture_for(key.device, key.pointer).filter(|capture| {
                capture.surface == sequence.surface
                    && capture.spec.button == key.button
                    && capture.press.is_some()
            })
        {
            capture.press = None;
            self.set_capture_for(key.device, key.pointer, Some(capture));
        }
    }

    /// Current virtual input time in seconds, advanced by [`Self::tick_caret`].
    pub fn input_time(&self) -> f64 {
        self.input.gestures.now
    }

    /// Updates the modifiers that accompany the next pointer gesture.
    pub fn set_input_modifiers(&mut self, modifiers: Modifiers) {
        self.input.gestures.modifiers = modifiers;
        self.refresh_drag_effect();
    }

    /// Modifiers used for the current pointer gesture.
    pub fn input_modifiers(&self) -> Modifiers {
        self.input.gestures.modifiers
    }

    /// Reports whether the platform window for this surface is active. Headless surfaces start active.
    pub fn window_has_focus(&self, root: NodeId) -> bool {
        !self
            .surface_ancestors(root)
            .any(|node| self.input.gestures.inactive_windows.contains(&node))
    }

    pub(crate) fn change_window_focus(&mut self, root: NodeId, active: bool) {
        let live = self.kind(root).is_some();
        let windows = &mut self.input.gestures.inactive_windows;
        let changed = if active {
            take_by(windows, |&window| window == root).is_some()
        } else if !windows.contains(&root) && live {
            windows.push(root);
            true
        } else {
            false
        };
        if changed {
            if !active {
                self.input.gestures.modifiers = Modifiers::default();
                self.break_click_sequence_in(root);
            }
            let mut after = None;
            while let Some((seat, id)) = self.next_focused_seat(after) {
                after = Some(seat);
                if self.surface_ancestors(id).any(|node| node == root) {
                    self.reset_caret_blink(id);
                    self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
                }
            }
            self.mark_semantics(root);
        }
    }

    pub(super) fn new_press(
        &mut self,
        root: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        owner: NodeId,
        point: [f32; 2],
    ) -> Press {
        let radius = self.tap_slop(pointer);
        let shifted = self.input_modifiers().shift;
        let gestures = &mut self.input.gestures;
        let count = take_by(&mut gestures.clicks, |click| {
            (click.surface, click.device, click.pointer, click.button)
                == (root, device, pointer, button)
        })
        .filter(|click| {
            !shifted
                && click.press.owner == owner
                && gestures.now - click.at <= CLICK_WINDOW
                && distance(point, click.press.point) <= radius
        })
        .map_or(1, |click| click.press.count % 3 + 1);
        Press {
            point,
            owner,
            count,
            shifted,
        }
    }

    pub(super) fn finish_click(
        &mut self,
        root: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        press: Press,
        point: [f32; 2],
    ) -> bool {
        if press.shifted
            || self.input_modifiers().shift
            || distance(press.point, point) > self.tap_slop(pointer)
        {
            return false;
        }
        let gestures = &mut self.input.gestures;
        gestures.clicks.retain(|click| {
            gestures.now - click.at <= CLICK_WINDOW
                && (click.surface, click.device, click.pointer, click.button)
                    != (root, device, pointer, button)
        });
        if gestures.clicks.len() == GestureArena::MAX_SEQUENCES
            && let Some((oldest, _)) = gestures
                .clicks
                .iter()
                .enumerate()
                .min_by(|(_, left), (_, right)| left.at.total_cmp(&right.at))
        {
            gestures.clicks.swap_remove(oldest);
        }
        gestures.clicks.push(Click {
            at: gestures.now,
            surface: root,
            device,
            pointer,
            button,
            press,
        });
        press.count == 2
    }

    pub(crate) fn break_click_sequence_in(&mut self, root: NodeId) {
        let mut clicks = std::mem::take(&mut self.input.gestures.clicks);
        clicks.retain(|click| click.surface != root && !self.is_within(click.press.owner, root));
        self.input.gestures.clicks = clicks;
    }

    pub(super) fn break_pointer_clicks(
        &mut self,
        surface: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
        button: Option<PointerButton>,
    ) {
        self.input.gestures.clicks.retain(|click| {
            (click.surface, click.device, click.pointer) != (surface, device, pointer)
                || button.is_some_and(|button| button != click.button)
        });
    }

    /// Advances the part of a frame that the input adapter has yet to advance.
    pub(crate) fn tick_frame_caret(&mut self, dt: f32) -> bool {
        let clock = &self.input.gestures;
        // Compare at frame-delta precision to preserve an adapter's exact input clock.
        let sampled = (clock.now - clock.frame_sample) as f32;
        let changed = self.tick_caret(dt - sampled);
        self.input.gestures.frame_sample = self.input.gestures.now;
        changed
    }

    /// Advances the virtual input clock in seconds. Returns whether a caret blink or delayed
    /// touch highlight changed the surface visuals.
    pub fn tick_caret(&mut self, dt: f32) -> bool {
        let advance = dt.is_finite() && dt > 0.0;
        if advance {
            self.input.gestures.now += f64::from(dt);
        }
        let highlight = self.settle_touch_highlights();
        if !advance {
            return highlight;
        }
        let mut changed = highlight;
        let mut after = None;
        while let Some((seat, id)) = self.next_focused_seat(after) {
            after = Some(seat);
            if let Some(root) = self.focus_surface(seat)
                && self.window_has_focus(root)
                && self.blink_target(root, id) == Some(seat)
                && let Some(half_period) = self.caret_half_period(id)
            {
                let elapsed = self.caret_elapsed(id);
                let cycle = 2.0 * half_period;
                let next = (elapsed + dt % cycle) % cycle;
                self.set_caret_elapsed(id, next);
                if (elapsed < half_period) != (next < half_period) {
                    changed = true;
                    self.mark_dirty(id, DirtyFlags::PAINT);
                }
            }
        }
        changed
    }

    /// Returns the delay until the next caret blink for a host's on-demand redraw scheduler.
    pub fn caret_redraw_after(&self, root: NodeId) -> Option<f32> {
        if !self.window_has_focus(root) {
            return None;
        }
        self.focused_seats()
            .filter_map(|(seat, id)| {
                (self.blink_target(root, id) == Some(seat)).then_some(())?;
                let half_period = self.caret_half_period(id)?;
                Some(half_period - self.caret_elapsed(id) % half_period)
            })
            .min_by(f32::total_cmp)
    }

    pub(crate) fn reset_caret_blink(&mut self, id: NodeId) {
        if self.caret_elapsed(id) != 0.0 {
            self.set_caret_elapsed(id, 0.0);
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
    }

    pub(crate) fn caret_is_visible(&self, root: NodeId, id: NodeId) -> bool {
        self.window_has_focus(root)
            && self.blink_target(root, id).is_some()
            && self
                .caret_half_period(id)
                .is_none_or(|half_period| self.caret_elapsed(id) < half_period)
    }

    fn caret_half_period(&self, id: NodeId) -> Option<f32> {
        if self.reduced_motion() {
            return None;
        }
        let millis = self
            .text_edit(id)?
            .config()
            .unwrap_or_default()
            .caret_blink_interval_ms?;
        (millis != 0).then_some(millis as f32 / 1000.0)
    }

    fn blink_target(&self, root: NodeId, id: NodeId) -> Option<SeatId> {
        let edit = self.selection_edit(id)?;
        if edit.selection().is_empty() && (edit.is_editing() || edit.config().is_some()) {
            self.visible_text_seat(root, id)
        } else {
            None
        }
    }
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
