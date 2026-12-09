//! Ownership and handoff for physical gesture sequences.

use smallvec::SmallVec;

use super::{
    DragEffect, DragKindId, InputDeviceId, PenSample, PhysicalSequenceId, PointerButton, PointerId,
    drag::ActiveTransfer,
};
use crate::{NodeId, OccupantEpoch, OccupantId, SeatId, spatial::TransformSpace};

const SEQUENCE_CAPACITY: usize = 16;
const CANDIDATE_CAPACITY: usize = 16;

/// An arena-issued generation for one routed gesture sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GestureId(pub u64);

/// A candidate slot within a gesture sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArenaCandidateId(pub u32);

/// Stamps one registration in the owning tree's gesture arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OwnerStamp {
    /// Node to which the arena delivers the gesture.
    pub node: NodeId,
    /// Occupancy at registration time. Reusing the node retires the old owner.
    pub occupant: OccupantEpoch,
    /// Controller registration generation within that occupancy.
    pub registration_gen: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Local axis on which a drag candidate measures movement.
pub enum DragAxis {
    /// Match motion on the local x axis.
    Horizontal,
    /// Match motion on the local y axis.
    Vertical,
    /// Match motion in any direction.
    Both,
}

/// Direction and settlement limits for a single-axis controller drag.
#[derive(Debug, Clone, Copy)]
pub struct AxisDragOptions {
    /// Allow travel in the negative direction along the drag's local axis.
    pub negative: bool,
    /// Allow travel in the positive direction along the drag's local axis.
    pub positive: bool,
    /// Let the release sample claim an otherwise unresolved press.
    pub claim_on_release: bool,
    /// Remain eligible for a handoff when a descendant pan wins and reaches its edge.
    pub scroll_handoff: bool,
}

/// Participation rules for one gesture candidate. Slop is in surface-local logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureSpec {
    /// Claims on eligible release, provided no earlier gesture won.
    Tap,
    /// Claims when motion on an allowed local axis exceeds the slop threshold.
    AxisDrag {
        /// Axis or axes on which the candidate can claim motion.
        axis: DragAxis,
        /// Minimum displacement before the drag can claim.
        slop: f32,
    },
    /// Claims on sufficiently large motion in any direction.
    FreeDrag {
        /// Minimum displacement from the press.
        slop: f32,
    },
    /// Claims after a sustained press within the allowed excursion.
    Hold {
        /// Elapsed press time required before the hold can claim.
        min_duration_ms: u64,
    },
    /// Claims a drag used to choose an item under the continuing press.
    PressDragPick {
        /// Minimum displacement before pick-by-drag can claim.
        slop: f32,
    },
    /// Claims direct panning for an eligible scroll container.
    ScrollPan {
        /// Horizontal scrolling can claim this press.
        horizontal: bool,
        /// Vertical scrolling can claim this press.
        vertical: bool,
    },
    /// Claims a payload drag that can continue across surfaces.
    TransferDrag {
        /// Kind advertised to drop targets when ownership is established.
        kind: DragKindId,
        /// Minimum displacement before the transfer can claim.
        slop: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// State of a candidate in one gesture sequence.
pub enum CandidateState {
    /// Still competing for ownership of the gesture.
    Pending,
    /// No longer eligible for delivery.
    Rejected,
    /// Owns the gesture and receives its subsequent samples.
    Claimed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Lifecycle of a physical press sequence inside the arena.
pub enum SequencePhase {
    /// The press route is open for candidate registration.
    Collecting,
    /// Collection is sealed and candidates are competing.
    Pending,
    /// One candidate has claimed the sequence.
    Won,
    /// The initiating pointer released.
    Ended,
    /// The sequence was cancelled before normal release.
    Cancelled,
}

/// Source identity retained by the host while a winning transfer drag crosses surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferDragHandoff {
    /// Device on which the transfer originated.
    pub device: InputDeviceId,
    /// Pointer identity on `device`.
    pub pointer: PointerId,
    /// Button that initiated the drag.
    pub button: PointerButton,
    /// Serial retained until source completion, including across surfaces.
    pub sequence: PhysicalSequenceId,
    /// Seat that owns the transfer.
    pub seat: SeatId,
    /// Occupant recorded when the source drag won.
    pub source: OccupantId,
    /// Payload kind offered to destination targets.
    pub kind: DragKindId,
    /// Currently requested drop operation, which may change with modifiers.
    pub effect: DragEffect,
}

impl TransferDragHandoff {
    /// Reconstructs the physical press credential for this handoff.
    pub const fn key(self) -> PointerSequenceKey {
        PointerSequenceKey {
            device: self.device,
            pointer: self.pointer,
            button: self.button,
            sequence: self.sequence,
        }
    }

    /// Stable across surfaces and effect changes.
    pub const fn identity(self) -> TransferDragIdentity {
        TransferDragIdentity {
            key: self.key(),
            seat: self.seat,
            source: self.source,
        }
    }
}

/// Correlates a physical transfer's handoff, drop, and source completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferDragIdentity {
    /// Press credential shared by source and destination.
    pub key: PointerSequenceKey,
    /// Seat that initiated the transfer.
    pub seat: SeatId,
    /// Source occupancy at admission time.
    pub source: OccupantId,
}

/// A press credential supplied by the input adapter. Pointer IDs may repeat across devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PointerSequenceKey {
    /// Device on which the pointer ID is scoped.
    pub device: InputDeviceId,
    /// Pointer that made the press.
    pub pointer: PointerId,
    /// Button that began the sequence.
    pub button: PointerButton,
    /// Adapter serial distinguishing successive presses on this device.
    pub sequence: PhysicalSequenceId,
}

impl PointerSequenceKey {
    /// Projects the credential to the key used for pan and scroll ownership.
    pub fn scroll_source(self) -> super::ScrollSourceId {
        super::ScrollSourceId {
            device: self.device,
            pointer: self.pointer,
            sequence: self.sequence,
        }
    }
}

#[derive(Debug, Clone, Copy)]
/// Read-only observation of a retained sequence, including terminal state until its slot is reused.
#[non_exhaustive]
pub struct PointerSequence {
    /// Physical identity captured at press time.
    pub key: PointerSequenceKey,
    /// Seat whose pointer route owns the sequence.
    pub seat: SeatId,
    /// Presenting root that admitted the press.
    pub surface: NodeId,
    /// Initial press point in surface-local logical pixels.
    pub down: [f32; 2],
    /// Most recent point in surface-local logical pixels.
    pub last: [f32; 2],
    /// Greatest observed distance from the press point, including coalesced samples.
    pub max_excursion: f32,
    /// Most recent sample's monotonic timestamp in nanoseconds.
    pub time_ns: u64,
    /// Current or terminal arbitration phase.
    pub phase: SequencePhase,
    /// Candidate selected to receive gesture delivery, when one claimed the sequence.
    pub winner: Option<ArenaCandidateId>,
    /// Whether the gesture suppressed the built-in click route.
    pub click_suppressed: bool,
}

#[derive(Debug, Clone, Copy)]
/// Candidate submitted while a press route is being collected.
pub struct GestureRegistration {
    /// Delivery endpoint with live occupancy and controller registration stamps.
    pub owner: OwnerStamp,
    /// Rule that determines when the candidate is ready to claim.
    pub spec: GestureSpec,
    /// Distance from the surface root. The deepest ready candidate wins a tie.
    pub depth: usize,
    /// Explicit non-tap handles claim on down. The initial delta is zero.
    pub immediate: bool,
    /// Applies the pointer's tap slop to this candidate's peak excursion.
    pub strict_tap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Reason a gesture sequence or candidate could not be admitted.
pub enum GestureAdmissionError {
    /// The arena's sequence or per-sequence candidate capacity is exhausted.
    Full,
    /// An active gesture already uses this physical press credential.
    DuplicateSequence,
    /// Collection is closed for this gesture.
    Sealed,
    /// The sequence or registration target is unavailable, or the press point is invalid.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// Notification delivered to a gesture candidate after arbitration or sampling.
pub enum GestureDelivery {
    /// The candidate lost ownership or its sequence was cancelled.
    Cancel,
    /// The built-in click for this press should be suppressed.
    SuppressClick,
    /// Grants ownership and delivers movement accumulated since the press.
    Begin {
        /// Cumulative displacement in the recipient's local coordinates.
        delta: [f32; 2],
    },
    /// Delivers movement to the winning candidate.
    Update {
        /// Displacement since the previous sample in the recipient's local coordinates.
        delta: [f32; 2],
    },
    /// The winning candidate's physical sequence ended normally.
    End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// One notification addressed to a specific candidate registration.
pub struct GestureEvent {
    /// Arena generation that identifies the gesture.
    pub gesture: GestureId,
    /// Candidate index scoped to `gesture`.
    pub candidate: ArenaCandidateId,
    /// Registered endpoint, including occupancy and registration generations.
    pub owner: OwnerStamp,
    /// Participation rule registered by the recipient.
    pub spec: GestureSpec,
    /// Notification for this stage of the gesture.
    pub delivery: GestureDelivery,
}

impl GestureEvent {
    /// The winning candidate's delta in its owner's coordinates. Begin is cumulative
    /// from the press, and Update is incremental from the previous sample.
    pub fn local_delta(self) -> Option<[f32; 2]> {
        match self.delivery {
            GestureDelivery::Begin { delta } | GestureDelivery::Update { delta } => Some(delta),
            _ => None,
        }
    }
}

/// Buffered deliveries from an arena operation, in notification order.
pub type GestureEvents = SmallVec<[GestureEvent; CANDIDATE_CAPACITY + 2]>;

#[derive(Debug, Clone, Copy)]
struct Candidate {
    registration: GestureRegistration,
    state: CandidateState,
    hold_slop: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
struct AxisDragPolicy {
    candidate: usize,
    axis: DragAxis,
    options: AxisDragOptions,
    release_space: Option<TransformSpace>,
}

impl AxisDragPolicy {
    fn allows(self, [x, y]: [f32; 2]) -> bool {
        let step = match self.axis {
            DragAxis::Horizontal => x,
            DragAxis::Vertical => y,
            DragAxis::Both => return false,
        };
        step < 0.0 && self.options.negative || step > 0.0 && self.options.positive
    }

    fn can_follow_pan(self, spec: GestureSpec) -> bool {
        self.options.scroll_handoff
            && matches!(spec, GestureSpec::ScrollPan { horizontal, vertical }
                if self.axis == DragAxis::Horizontal && horizontal || self.axis == DragAxis::Vertical && vertical)
    }
}

impl Candidate {
    fn event(self, gesture: GestureId, index: usize, delivery: GestureDelivery) -> GestureEvent {
        GestureEvent {
            gesture,
            candidate: ArenaCandidateId(index as u32),
            owner: self.registration.owner,
            spec: self.registration.spec,
            delivery,
        }
    }
}

#[derive(Debug)]
struct SequenceSlot {
    id: GestureId,
    sequence: PointerSequence,
    down_time_ns: u64,
    tap_slop: f32,
    legacy: bool,
    sampled: bool,
    last_sample: Option<GestureEvent>,
    candidates: SmallVec<[Candidate; CANDIDATE_CAPACITY]>,
    axis_drags: SmallVec<[AxisDragPolicy; 2]>,
    transfer: Option<ActiveTransfer>,
}

impl SequenceSlot {
    fn active(&self) -> bool {
        !matches!(
            self.sequence.phase,
            SequencePhase::Ended | SequencePhase::Cancelled
        )
    }

    fn observe(&mut self, point: [f32; 2], time_ns: u64) {
        self.sampled = true;
        if point.into_iter().all(f32::is_finite) {
            self.sequence.last = point;
            self.observe_excursion(point);
        }
        self.sequence.time_ns = self.sequence.time_ns.max(time_ns);
    }

    fn observe_excursion(&mut self, point: [f32; 2]) {
        let [x, y] = difference(self.sequence.down, point);
        self.sequence.max_excursion = self.sequence.max_excursion.max(x.hypot(y));
    }

    fn register(
        &mut self,
        registration: GestureRegistration,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let index = self.candidates.len();
        if index == CANDIDATE_CAPACITY {
            return Err(GestureAdmissionError::Full);
        }
        self.candidates.push(Candidate {
            registration,
            state: CandidateState::Pending,
            hold_slop: None,
        });
        Ok(ArenaCandidateId(index as u32))
    }

    fn reject(&mut self, index: usize, events: &mut GestureEvents, suppress: bool) {
        let candidate = &mut self.candidates[index];
        if candidate.state == CandidateState::Rejected {
            return;
        }
        events.push(candidate.event(self.id, index, GestureDelivery::Cancel));
        candidate.state = CandidateState::Rejected;
        if suppress
            && candidate.registration.spec == GestureSpec::Tap
            && !self.candidates.iter().any(|candidate| {
                candidate.state == CandidateState::Pending
                    && candidate.registration.spec == GestureSpec::Tap
            })
        {
            self.suppress_click(index, events);
        }
    }

    fn suppress_click(&mut self, index: usize, events: &mut GestureEvents) {
        if !self.sequence.click_suppressed {
            self.sequence.click_suppressed = true;
            events.push(self.candidates[index].event(
                self.id,
                index,
                GestureDelivery::SuppressClick,
            ));
        }
    }

    fn claim(&mut self, index: usize, delta: [f32; 2], events: &mut GestureEvents) {
        let winner = self.candidates[index].registration;
        let suppress = winner.spec != GestureSpec::Tap;
        for loser in 0..self.candidates.len() {
            let awaits_edge = self.candidates[loser].registration.depth < winner.depth
                && self
                    .axis_drag_policy(loser)
                    .is_some_and(|policy| policy.can_follow_pan(winner.spec));
            if loser != index && !awaits_edge {
                self.reject(loser, events, suppress);
            }
        }
        if suppress {
            self.suppress_click(index, events);
        }
        self.candidates[index].state = CandidateState::Claimed;
        self.sequence.phase = SequencePhase::Won;
        self.sequence.winner = Some(ArenaCandidateId(index as u32));
        let event = self.candidates[index].event(self.id, index, GestureDelivery::Begin { delta });
        self.last_sample = Some(event);
        events.push(event);
    }

    fn hold_deadline(&self) -> Option<u64> {
        if self.sequence.phase != SequencePhase::Pending {
            return None;
        }
        self.candidates
            .iter()
            .filter_map(|candidate| match candidate.registration.spec {
                GestureSpec::Hold { min_duration_ms }
                    if candidate.state == CandidateState::Pending =>
                {
                    Some(
                        self.down_time_ns
                            .saturating_add(min_duration_ms.saturating_mul(1_000_000)),
                    )
                }
                _ => None,
            })
            .min()
    }

    fn choose(
        &self,
        mut ready: impl FnMut(usize, GestureRegistration) -> Option<[f32; 2]>,
    ) -> Option<(usize, [f32; 2])> {
        self.candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.state == CandidateState::Pending)
            .filter_map(|(index, candidate)| {
                Some((
                    index,
                    candidate.registration.depth,
                    ready(index, candidate.registration)?,
                ))
            })
            .max_by_key(|&(index, depth, _)| (depth, std::cmp::Reverse(index)))
            .map(|(index, _, delta)| (index, delta))
    }

    fn axis_drag_policy(&self, index: usize) -> Option<AxisDragPolicy> {
        self.axis_drags
            .iter()
            .copied()
            .find(|policy| policy.candidate == index)
    }

    fn has_two_axis_scroll_chain(&self) -> bool {
        let (horizontal, vertical) = self
            .candidates
            .iter()
            .filter(|candidate| candidate.state == CandidateState::Pending)
            .fold((false, false), |(x, y), candidate| {
                match candidate.registration.spec {
                    GestureSpec::ScrollPan {
                        horizontal,
                        vertical,
                    } => (x || horizontal, y || vertical),
                    _ => (x, y),
                }
            });
        horizontal && vertical
    }
}

/// Per-tree owner of gesture sequences and candidate arbitration.
#[derive(Debug, Default)]
pub struct GestureArena {
    slots: Vec<SequenceSlot>,
    generation: u32,
    legacy_sequence: u64,
    pub(super) strict_taps: slotmap::SparseSecondaryMap<NodeId, OccupantEpoch>,
}

impl GestureArena {
    pub(super) const MAX_SEQUENCES: usize = SEQUENCE_CAPACITY;

    /// Opens candidate collection at a finite surface-local press point and timestamp.
    /// Returns an error for a duplicate press credential or when all sequence slots are reserved.
    pub fn begin(
        &mut self,
        key: PointerSequenceKey,
        seat: SeatId,
        surface: NodeId,
        down: [f32; 2],
        time_ns: u64,
        slop: f32,
    ) -> Result<GestureId, GestureAdmissionError> {
        if !down.into_iter().all(f32::is_finite) {
            return Err(GestureAdmissionError::Unavailable);
        }
        if self.active_id(key).is_some() {
            return Err(GestureAdmissionError::DuplicateSequence);
        }
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.active() && slot.transfer.is_none())
            .unwrap_or(self.slots.len());
        if index == SEQUENCE_CAPACITY {
            return Err(GestureAdmissionError::Full);
        }
        if self.slots.capacity() == 0 {
            self.slots.reserve_exact(SEQUENCE_CAPACITY);
        }
        self.generation = self.generation.wrapping_add(1);
        let id = GestureId((u64::from(self.generation) << 32) | index as u64);
        let slot = SequenceSlot {
            id,
            sequence: PointerSequence {
                key,
                seat,
                surface,
                down,
                last: down,
                max_excursion: 0.0,
                time_ns,
                phase: SequencePhase::Collecting,
                winner: None,
                click_suppressed: false,
            },
            down_time_ns: time_ns,
            tap_slop: slop.max(0.0),
            legacy: false,
            sampled: false,
            last_sample: None,
            candidates: SmallVec::new(),
            axis_drags: SmallVec::new(),
            transfer: None,
        };
        if index == self.slots.len() {
            self.slots.push(slot);
        } else {
            self.slots[index] = slot;
        }
        Ok(id)
    }

    pub(super) fn begin_legacy(
        &mut self,
        (surface, seat): (NodeId, SeatId),
        pointer: (InputDeviceId, PointerId, PointerButton),
        point: [f32; 2],
        time_ns: u64,
        slop: f32,
        sequence: Option<PhysicalSequenceId>,
    ) -> Result<GestureId, GestureAdmissionError> {
        let sequence = sequence.unwrap_or_else(|| {
            self.legacy_sequence = self.legacy_sequence.wrapping_add(1);
            PhysicalSequenceId(self.legacy_sequence)
        });
        let key = PointerSequenceKey {
            device: pointer.0,
            pointer: pointer.1,
            button: pointer.2,
            sequence,
        };
        self.begin(key, seat, surface, point, time_ns, slop)
            .inspect(|&id| self.set_legacy(id))
    }

    pub(super) fn set_legacy(&mut self, id: GestureId) {
        if let Some(slot) = self.slot_mut(id) {
            slot.legacy = true;
        }
    }

    pub(super) fn is_legacy(&self, id: GestureId) -> bool {
        self.slot(id).is_some_and(|slot| slot.legacy)
    }

    pub(super) fn legacy_id(
        &self,
        surface: NodeId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<GestureId> {
        self.legacy_id_for(surface, InputDeviceId::DEFAULT, pointer, button)
    }

    pub(super) fn legacy_id_for(
        &self,
        surface: NodeId,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<GestureId> {
        self.slots
            .iter()
            .find(|slot| {
                slot.legacy
                    && slot.active()
                    && slot.sequence.surface == surface
                    && slot.sequence.key.device == device
                    && slot.sequence.key.pointer == pointer
                    && slot.sequence.key.button == button
            })
            .map(|slot| slot.id)
    }

    /// Looks up an active gesture by its full physical press credential.
    pub fn active_id(&self, key: PointerSequenceKey) -> Option<GestureId> {
        self.slots
            .iter()
            .find(|slot| slot.active() && slot.sequence.key == key)
            .map(|slot| slot.id)
    }

    /// Borrows the sequence observation while its arena generation is retained.
    pub fn sequence(&self, id: GestureId) -> Option<&PointerSequence> {
        self.slot(id).map(|slot| &slot.sequence)
    }

    /// Last winning Begin/Update sample delivered on this gesture, without replaying raw input.
    pub fn last_sample(&self, id: GestureId) -> Option<GestureEvent> {
        self.slot(id)?.last_sample
    }

    pub(super) fn hold_deadlines(&self) -> impl Iterator<Item = (GestureId, u64)> + '_ {
        self.slots
            .iter()
            .filter_map(|slot| Some((slot.id, slot.hold_deadline()?)))
    }

    /// The winning registration, including after the sequence ends while its slot is retained.
    pub fn winner_registration(&self, id: GestureId) -> Option<GestureRegistration> {
        self.candidate_registration(id, self.sequence(id)?.winner?)
    }

    pub(super) fn candidate_registration(
        &self,
        id: GestureId,
        candidate: ArenaCandidateId,
    ) -> Option<GestureRegistration> {
        Some(
            self.slot(id)?
                .candidates
                .get(candidate.0 as usize)?
                .registration,
        )
    }

    pub(super) fn has_scroll_candidate(&self, id: GestureId) -> bool {
        self.slot(id).is_some_and(|slot| {
            slot.candidates.iter().any(|candidate| {
                matches!(candidate.registration.spec, GestureSpec::ScrollPan { .. })
            })
        })
    }

    pub(super) fn has_active_hold_candidate(&self, id: GestureId) -> bool {
        self.slot(id).is_some_and(|slot| {
            slot.active()
                && slot.candidates.iter().any(|candidate| {
                    matches!(candidate.registration.spec, GestureSpec::Hold { .. })
                        && candidate.state != CandidateState::Rejected
                })
        })
    }

    /// Reads a candidate's state while both the gesture and candidate index remain available.
    pub fn candidate_state(
        &self,
        id: GestureId,
        candidate: ArenaCandidateId,
    ) -> Option<CandidateState> {
        self.slot(id)?
            .candidates
            .get(candidate.0 as usize)
            .map(|candidate| candidate.state)
    }

    fn slot(&self, id: GestureId) -> Option<&SequenceSlot> {
        self.slots
            .get(id.0 as u32 as usize)
            .filter(|slot| slot.id == id)
    }

    fn slot_mut(&mut self, id: GestureId) -> Option<&mut SequenceSlot> {
        self.slots
            .get_mut(id.0 as u32 as usize)
            .filter(|slot| slot.id == id)
    }

    /// Adds a candidate to an open press collection and returns its index in that sequence.
    pub fn register(
        &mut self,
        id: GestureId,
        registration: GestureRegistration,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let slot = self
            .slot_mut(id)
            .ok_or(GestureAdmissionError::Unavailable)?;
        if slot.sequence.phase != SequencePhase::Collecting {
            return Err(GestureAdmissionError::Sealed);
        }
        slot.register(registration)
    }

    pub(super) fn set_hold_slop(&mut self, id: GestureId, candidate: ArenaCandidateId, slop: f32) {
        if let Some(candidate) = self
            .slot_mut(id)
            .and_then(|slot| slot.candidates.get_mut(candidate.0 as usize))
        {
            candidate.hold_slop = Some(slop);
        }
    }

    pub(super) fn configure_axis_drag(
        &mut self,
        id: GestureId,
        candidate: ArenaCandidateId,
        options: AxisDragOptions,
        space: TransformSpace,
    ) -> bool {
        let index = candidate.0 as usize;
        let Some(slot) = self.slot_mut(id).filter(|slot| !slot.sampled) else {
            return false;
        };
        let Some(candidate) = slot.candidates.get(index) else {
            return false;
        };
        let GestureSpec::AxisDrag { axis, .. } = candidate.registration.spec else {
            return false;
        };
        if candidate.state != CandidateState::Pending
            || axis == DragAxis::Both
            || slot.axis_drag_policy(index).is_some()
        {
            return false;
        }
        slot.axis_drags.push(AxisDragPolicy {
            candidate: index,
            axis,
            options,
            release_space: options.claim_on_release.then_some(space),
        });
        true
    }

    pub(super) fn handoff_scroll_pan(
        &mut self,
        id: GestureId,
        candidate: ArenaCandidateId,
        delta: [f32; 2],
        distance: f32,
    ) -> GestureEvents {
        let mut events = GestureEvents::new();
        let index = candidate.0 as usize;
        if let Some(slot) = self.slot_mut(id)
            && slot.sequence.phase == SequencePhase::Won
            && let Some(policy) = slot.axis_drag_policy(index)
            && slot.sequence.winner.is_some_and(|winner| {
                policy.can_follow_pan(slot.candidates[winner.0 as usize].registration.spec)
            })
            && slot.candidates.get(index).is_some_and(|candidate| {
                let spec = candidate.registration.spec;
                candidate.state == CandidateState::Pending
                    && policy.allows(delta)
                    && gesture_ready(spec, delta, distance, slot.tap_slop, 0)
            })
        {
            slot.claim(index, delta, &mut events);
        }
        events
    }

    pub(super) fn register_control(
        &mut self,
        id: GestureId,
        registration: GestureRegistration,
    ) -> Result<(ArenaCandidateId, bool), GestureAdmissionError> {
        let slot = self
            .slot_mut(id)
            .ok_or(GestureAdmissionError::Unavailable)?;
        if slot.sampled {
            return Err(GestureAdmissionError::Sealed);
        }
        if slot.sequence.phase == SequencePhase::Collecting {
            return slot.register(registration).map(|id| (id, false));
        }
        if !slot.legacy || slot.sequence.phase != SequencePhase::Pending {
            return Err(GestureAdmissionError::Sealed);
        }
        let candidate = slot.register(registration)?;
        if matches!(
            registration.spec,
            GestureSpec::AxisDrag { .. } | GestureSpec::FreeDrag { .. }
        ) {
            for candidate in &mut slot.candidates {
                if candidate.registration.spec == GestureSpec::Tap {
                    candidate.registration.strict_tap = true;
                }
            }
        }
        if registration.immediate {
            slot.sequence.phase = SequencePhase::Collecting;
        }
        Ok((candidate, registration.immediate))
    }

    /// Closes collection and immediately resolves any ready explicit handle.
    pub fn seal(&mut self, id: GestureId) -> GestureEvents {
        let mut events = GestureEvents::new();
        if let Some(slot) = self
            .slot_mut(id)
            .filter(|slot| slot.sequence.phase == SequencePhase::Collecting)
        {
            slot.sequence.phase = SequencePhase::Pending;
            if let Some((index, delta)) = slot.choose(|_, candidate| {
                (candidate.immediate && candidate.spec != GestureSpec::Tap).then_some([0.0; 2])
            }) {
                slot.claim(index, delta, &mut events);
            }
        }
        events
    }

    pub(super) fn note_excursion(&mut self, id: GestureId, samples: &[PenSample]) {
        if !samples.is_empty()
            && let Some(slot) = self.slot_mut(id).filter(|slot| slot.active())
        {
            for sample in samples {
                if sample.point.into_iter().all(f32::is_finite) {
                    slot.observe_excursion(sample.point);
                }
            }
        }
    }

    /// Route coalesced points in timestamp order to preserve the furthest excursion.
    /// The projection converts a segment between two surface points into an owner's local delta.
    pub fn advance(
        &mut self,
        id: GestureId,
        point: [f32; 2],
        time_ns: u64,
        mut project: impl FnMut(OwnerStamp, [f32; 2], [f32; 2]) -> Option<[f32; 2]>,
    ) -> GestureEvents {
        let mut events = GestureEvents::new();
        let Some(slot) = self.slot_mut(id).filter(|slot| slot.active()) else {
            return events;
        };
        let previous = slot.sequence.last;
        slot.observe(point, time_ns);
        let sequence = slot.sequence;
        if let Some(winner) = sequence.winner {
            let index = winner.0 as usize;
            let candidate = slot.candidates[index];
            if let Some(delta) = project(candidate.registration.owner, previous, sequence.last) {
                let event = candidate.event(id, index, GestureDelivery::Update { delta });
                slot.last_sample = Some(event);
                events.push(event);
            }
        } else if sequence.phase == SequencePhase::Pending {
            slot.reject_excursion(&mut events);
            let elapsed = sequence.time_ns.saturating_sub(slot.down_time_ns);
            let [dx, dy] = difference(sequence.down, sequence.last);
            let distance = dx.hypot(dy);
            let ready = slot.choose(|index, candidate| {
                let delta =
                    project(candidate.owner, sequence.down, sequence.last).or_else(|| {
                        matches!(candidate.spec, GestureSpec::Hold { .. }).then_some([0.0; 2])
                    })?;
                (gesture_ready(candidate.spec, delta, distance, slot.tap_slop, elapsed)
                    && slot
                        .axis_drag_policy(index)
                        .is_none_or(|policy| policy.allows(delta)))
                .then_some(delta)
            });
            // A scroll chain can expose both axes through separate viewports.
            // Resolve a balanced diagonal at its deepest pan when no directional
            // candidate is ready, so each axis still reaches its own receiver.
            let ready = ready.or_else(|| {
                if distance <= slot.tap_slop
                    || !distance.is_finite()
                    || !slot.has_two_axis_scroll_chain()
                {
                    return None;
                }
                slot.choose(|_, candidate| {
                    if !matches!(candidate.spec, GestureSpec::ScrollPan { .. }) {
                        return None;
                    }
                    let [x, y] = project(candidate.owner, sequence.down, sequence.last)?;
                    (x.is_finite() && x != 0.0 && x.abs() == y.abs()).then_some([x, y])
                })
            });
            if let Some((index, delta)) = ready {
                slot.claim(index, delta, &mut events);
            }
        }
        events
    }

    /// Processes the final position, optionally claims a pending tap, and ends the sequence.
    /// A tap must have survived excursion checks and click suppression.
    pub fn release(
        &mut self,
        id: GestureId,
        point: [f32; 2],
        time_ns: u64,
        allow_tap: bool,
    ) -> GestureEvents {
        let mut events = GestureEvents::new();
        let Some(slot) = self.slot_mut(id).filter(|slot| slot.active()) else {
            return events;
        };
        slot.observe(point, time_ns);
        slot.reject_excursion(&mut events);
        if slot.sequence.phase == SequencePhase::Pending
            && !slot.axis_drags.is_empty()
            && point.into_iter().all(f32::is_finite)
        {
            let down = slot.sequence.down;
            let [dx, dy] = difference(down, point);
            let ready = slot.choose(|index, candidate| {
                let policy = slot.axis_drag_policy(index)?;
                let space = policy.release_space?;
                let delta = difference(space.unproject(down)?, space.unproject(point)?);
                (policy.allows(delta)
                    && gesture_ready(candidate.spec, delta, dx.hypot(dy), slot.tap_slop, 0))
                .then_some(delta)
            });
            if let Some((index, delta)) = ready {
                slot.claim(index, delta, &mut events);
            }
        }
        if slot.sequence.phase == SequencePhase::Pending
            && allow_tap
            && !slot.sequence.click_suppressed
            && let Some((index, delta)) =
                slot.choose(|_, candidate| (candidate.spec == GestureSpec::Tap).then_some([0.0; 2]))
        {
            slot.claim(index, delta, &mut events);
        }
        if let Some(winner) = slot.sequence.winner {
            let index = winner.0 as usize;
            for loser in 0..slot.candidates.len() {
                if loser != index {
                    slot.reject(loser, &mut events, false);
                }
            }
            events.push(slot.candidates[index].event(id, index, GestureDelivery::End));
        } else {
            for index in 0..slot.candidates.len() {
                slot.reject(index, &mut events, true);
            }
        }
        slot.sequence.phase = SequencePhase::Ended;
        events
    }

    /// Cancels an active sequence and returns the resulting candidate notifications.
    pub fn cancel(&mut self, id: GestureId) -> GestureEvents {
        let mut events = GestureEvents::new();
        if let Some(slot) = self.slot_mut(id).filter(|slot| slot.active()) {
            slot.sequence.phase = SequencePhase::Cancelled;
            for index in 0..slot.candidates.len() {
                slot.reject(index, &mut events, true);
            }
        }
        events
    }

    pub(super) fn revoke_invalid(
        &mut self,
        id: GestureId,
        mut valid: impl FnMut(ArenaCandidateId, GestureRegistration) -> bool,
    ) -> GestureEvents {
        let mut events = GestureEvents::new();
        let Some(slot) = self.slot_mut(id).filter(|slot| slot.active()) else {
            return events;
        };
        if let Some(winner) = slot.sequence.winner
            && !valid(winner, slot.candidates[winner.0 as usize].registration)
        {
            return self.cancel(id);
        }
        for index in 0..slot.candidates.len() {
            let candidate = slot.candidates[index];
            if candidate.state == CandidateState::Pending
                && !valid(ArenaCandidateId(index as u32), candidate.registration)
            {
                slot.reject(index, &mut events, true);
            }
        }
        if !events.is_empty()
            && slot
                .candidates
                .iter()
                .all(|candidate| candidate.state == CandidateState::Rejected)
        {
            slot.sequence.phase = SequencePhase::Cancelled;
        }
        events
    }

    pub(super) fn active_sequences(&self) -> impl Iterator<Item = (GestureId, &PointerSequence)> {
        self.slots
            .iter()
            .filter(|slot| slot.active())
            .map(|slot| (slot.id, &slot.sequence))
    }

    pub(super) fn matching(
        &self,
        matches: impl Fn(GestureId, &PointerSequence, OwnerStamp) -> bool,
    ) -> SmallVec<[GestureId; SEQUENCE_CAPACITY]> {
        self.slots
            .iter()
            .filter(|slot| {
                slot.active()
                    && slot.candidates.iter().any(|candidate| {
                        candidate.state != CandidateState::Rejected
                            && matches(slot.id, &slot.sequence, candidate.registration.owner)
                    })
            })
            .map(|slot| slot.id)
            .collect()
    }

    pub(super) fn transfers(&self) -> impl Iterator<Item = (GestureId, &ActiveTransfer)> {
        self.slots
            .iter()
            .filter_map(|slot| Some((slot.id, slot.transfer.as_ref()?)))
    }

    pub(super) fn transfer(&self, id: GestureId) -> Option<&ActiveTransfer> {
        self.slot(id)?.transfer.as_ref()
    }

    pub(super) fn transfer_mut(&mut self, id: GestureId) -> Option<&mut ActiveTransfer> {
        self.slot_mut(id)?.transfer.as_mut()
    }

    pub(super) fn attach_transfer(&mut self, id: GestureId, transfer: ActiveTransfer) {
        if let Some(slot) = self.slot_mut(id) {
            slot.transfer = Some(transfer);
        }
    }

    pub(super) fn detach_transfer(
        &mut self,
        id: GestureId,
        cancelled: bool,
    ) -> Option<ActiveTransfer> {
        let slot = self.slot_mut(id)?;
        let transfer = slot.transfer.take()?;
        slot.sequence.phase = if cancelled {
            SequencePhase::Cancelled
        } else {
            SequencePhase::Ended
        };
        Some(transfer)
    }

    pub(super) fn adopt_transfer(&mut self, id: GestureId) {
        if let Some(slot) = self.slot_mut(id) {
            slot.sequence.phase = SequencePhase::Won;
            slot.sequence.winner = Some(ArenaCandidateId(0));
            slot.sequence.click_suppressed = true;
            slot.candidates[0].state = CandidateState::Claimed;
        }
    }

    pub(super) fn refresh_legacy_transfer_candidate(
        &mut self,
        node: NodeId,
        occupant: OccupantEpoch,
        registration_gen: u32,
        kind: DragKindId,
    ) {
        for slot in &mut self.slots {
            if !slot.legacy
                || !matches!(
                    slot.sequence.phase,
                    SequencePhase::Collecting | SequencePhase::Pending
                )
                || slot.transfer.is_some()
            {
                continue;
            }
            for candidate in &mut slot.candidates {
                if candidate.state == CandidateState::Pending
                    && candidate.registration.owner.node == node
                    && candidate.registration.owner.occupant == occupant
                    && let GestureSpec::TransferDrag {
                        kind: spec_kind, ..
                    } = &mut candidate.registration.spec
                {
                    candidate.registration.owner.registration_gen = registration_gen;
                    *spec_kind = kind;
                }
            }
        }
    }
}

impl SequenceSlot {
    fn reject_excursion(&mut self, events: &mut GestureEvents) {
        for index in 0..self.candidates.len() {
            let candidate = self.candidates[index];
            if candidate.state == CandidateState::Pending
                && match candidate.registration.spec {
                    GestureSpec::Tap => {
                        candidate.registration.strict_tap
                            && self.sequence.max_excursion > self.tap_slop
                    }
                    GestureSpec::Hold { .. } => {
                        self.sequence.max_excursion > candidate.hold_slop.unwrap_or(self.tap_slop)
                    }
                    _ => false,
                }
            {
                self.reject(index, events, true);
            }
        }
    }
}

fn difference(from: [f32; 2], to: [f32; 2]) -> [f32; 2] {
    [to[0] - from[0], to[1] - from[1]]
}

fn gesture_ready(
    spec: GestureSpec,
    [x, y]: [f32; 2],
    distance: f32,
    tap_slop: f32,
    elapsed_ns: u64,
) -> bool {
    if !distance.is_finite() || !x.is_finite() || !y.is_finite() {
        return false;
    }
    match spec {
        GestureSpec::Tap => false,
        GestureSpec::AxisDrag {
            axis: DragAxis::Horizontal,
            slop,
        } => distance > slop && x != 0.0 && x.abs() >= y.abs(),
        GestureSpec::AxisDrag {
            axis: DragAxis::Vertical,
            slop,
        } => distance > slop && y != 0.0 && y.abs() >= x.abs(),
        GestureSpec::AxisDrag {
            axis: DragAxis::Both,
            slop,
        }
        | GestureSpec::FreeDrag { slop }
        | GestureSpec::PressDragPick { slop }
        | GestureSpec::TransferDrag { slop, .. } => distance > slop,
        GestureSpec::Hold { min_duration_ms } => {
            elapsed_ns >= min_duration_ms.saturating_mul(1_000_000)
        }
        GestureSpec::ScrollPan {
            horizontal,
            vertical,
        } => {
            distance > tap_slop
                && match (horizontal, vertical) {
                    (true, true) => x != 0.0 || y != 0.0,
                    (true, false) => x.abs() > y.abs(),
                    (false, true) => y.abs() > x.abs(),
                    (false, false) => false,
                }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(device: u64, button: PointerButton, serial: u64) -> PointerSequenceKey {
        PointerSequenceKey {
            device: InputDeviceId(device),
            pointer: PointerId::Touch(7),
            button,
            sequence: PhysicalSequenceId(serial),
        }
    }

    fn begin(arena: &mut GestureArena, key: PointerSequenceKey) -> GestureId {
        arena
            .begin(key, SeatId::PRIMARY, NodeId::default(), [0.0; 2], 0, 4.0)
            .unwrap()
    }

    fn candidate(spec: GestureSpec, depth: usize) -> GestureRegistration {
        GestureRegistration {
            owner: OwnerStamp {
                node: NodeId::default(),
                occupant: OccupantEpoch::INITIAL,
                registration_gen: 7,
            },
            spec,
            depth,
            immediate: false,
            strict_tap: false,
        }
    }

    fn project(_: OwnerStamp, from: [f32; 2], to: [f32; 2]) -> Option<[f32; 2]> {
        Some(difference(from, to))
    }

    #[test]
    fn single_axis_scroll_requires_dominance_and_two_axis_scroll_accepts_diagonals() {
        for (horizontal, vertical, delta, claims) in [
            (true, false, [1.0, 60.0], false),
            (true, false, [-60.0, 1.0], true),
            (false, true, [60.0, 1.0], false),
            (false, true, [1.0, -60.0], true),
            (false, true, [60.0, 60.0], false),
            (true, true, [60.0, 60.0], true),
        ] {
            let mut arena = GestureArena::default();
            let id = begin(&mut arena, key(2, PointerButton::Primary, 3));
            arena
                .register(
                    id,
                    candidate(
                        GestureSpec::ScrollPan {
                            horizontal,
                            vertical,
                        },
                        1,
                    ),
                )
                .unwrap();
            assert!(arena.seal(id).is_empty());
            let events = arena.advance(id, delta, 1, project);
            assert_eq!(
                events
                    .iter()
                    .any(|event| matches!(event.delivery, GestureDelivery::Begin { .. })),
                claims
            );
        }
    }

    #[test]
    fn one_winner_cancels_then_begins_in_depth_and_registration_order() {
        let mut arena = GestureArena::default();
        let id = begin(&mut arena, key(2, PointerButton::Primary, 3));
        let tap = arena.register(id, candidate(GestureSpec::Tap, 8)).unwrap();
        let shallow = arena
            .register(id, candidate(GestureSpec::FreeDrag { slop: 5.0 }, 1))
            .unwrap();
        let winner = arena
            .register(
                id,
                candidate(
                    GestureSpec::AxisDrag {
                        axis: DragAxis::Vertical,
                        slop: 5.0,
                    },
                    3,
                ),
            )
            .unwrap();
        let last = arena
            .register(id, candidate(GestureSpec::FreeDrag { slop: 5.0 }, 3))
            .unwrap();
        assert!(arena.seal(id).is_empty());
        assert_eq!(
            arena.register(id, candidate(GestureSpec::Tap, 0)),
            Err(GestureAdmissionError::Sealed)
        );
        let events = arena.advance(id, [8.0, 0.0], 10, |_, from, to| {
            let [x, y] = difference(from, to);
            Some([-y, x])
        });
        assert_eq!(events.last().unwrap().candidate, winner);
        assert_eq!(
            events.last().unwrap().delivery,
            GestureDelivery::Begin { delta: [0.0, 8.0] }
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.delivery, GestureDelivery::Begin { .. }))
                .count(),
            1
        );
        for loser in [tap, shallow, last] {
            assert!(
                events[..events.len() - 1]
                    .iter()
                    .any(|event| event.candidate == loser
                        && event.delivery == GestureDelivery::Cancel)
            );
            assert_eq!(
                arena.candidate_state(id, loser),
                Some(CandidateState::Rejected)
            );
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| event.delivery == GestureDelivery::SuppressClick)
                .count(),
            1
        );
        assert_eq!(arena.advance(id, [16.0, 0.0], 20, project).len(), 1);
        let terminal = arena.release(id, [16.0, 0.0], 30, true);
        assert_eq!(terminal.len(), 1);
        assert_eq!(terminal[0].delivery, GestureDelivery::End);
        assert!(arena.release(id, [16.0, 0.0], 30, true).is_empty());
        assert_eq!(arena.sequence(id).unwrap().phase, SequencePhase::Ended);
    }

    #[test]
    fn surface_slop_and_local_axis_are_independent() {
        let mut arena = GestureArena::default();
        let id = begin(&mut arena, key(2, PointerButton::Primary, 3));
        arena
            .register(
                id,
                candidate(
                    GestureSpec::AxisDrag {
                        axis: DragAxis::Vertical,
                        slop: 5.0,
                    },
                    1,
                ),
            )
            .unwrap();
        let _ = arena.seal(id);
        assert!(arena.advance(id, [10.0, 0.0], 1, project).is_empty());
        let project = |_, from, to| {
            let [x, y] = difference(from, to);
            Some([-y * 0.25, x * 0.25])
        };
        assert!(arena.advance(id, [4.0, 0.0], 2, project).is_empty());
        assert_eq!(
            arena
                .advance(id, [8.0, 0.0], 3, project)
                .last()
                .unwrap()
                .delivery,
            GestureDelivery::Begin { delta: [0.0, 2.0] }
        );
    }

    #[test]
    fn strict_tap_remembers_peak_and_hold_uses_injected_time() {
        let mut arena = GestureArena::default();
        let press = key(2, PointerButton::Primary, 11);
        let id = begin(&mut arena, press);
        let mut tap = candidate(GestureSpec::Tap, 1);
        tap.strict_tap = true;
        arena.register(id, tap).unwrap();
        let _ = arena.seal(id);
        let events = arena.advance(id, [20.0, 0.0], 10, project);
        assert_eq!(events[0].delivery, GestureDelivery::Cancel);
        assert_eq!(events[1].delivery, GestureDelivery::SuppressClick);
        let _ = arena.advance(id, [0.0; 2], 20, project);
        assert!(arena.release(id, [0.0; 2], 30, true).is_empty());
        assert_eq!(arena.sequence(id).unwrap().max_excursion, 20.0);

        let hold = begin(&mut arena, press);
        arena
            .register(
                hold,
                candidate(
                    GestureSpec::Hold {
                        min_duration_ms: 30,
                    },
                    1,
                ),
            )
            .unwrap();
        let _ = arena.seal(hold);
        assert!(
            arena
                .advance(hold, [0.0; 2], 29_999_999, project)
                .is_empty()
        );
        assert_eq!(
            arena
                .advance(hold, [0.0; 2], 30_000_000, project)
                .last()
                .unwrap()
                .delivery,
            GestureDelivery::Begin { delta: [0.0; 2] }
        );
    }

    #[test]
    fn rejecting_a_strict_tap_keeps_an_eligible_wide_tap_pending() {
        let mut arena = GestureArena::default();
        let id = begin(&mut arena, key(2, PointerButton::Primary, 11));
        let mut strict = candidate(GestureSpec::Tap, 2);
        strict.strict_tap = true;
        let strict_id = arena.register(id, strict).unwrap();
        let wide_id = arena.register(id, candidate(GestureSpec::Tap, 1)).unwrap();
        assert!(arena.seal(id).is_empty());

        let events = arena.advance(id, [20.0, 0.0], 10, project);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].candidate, strict_id);
        assert_eq!(events[0].delivery, GestureDelivery::Cancel);
        assert!(arena.advance(id, [0.0; 2], 20, project).is_empty());
        let events = arena.release(id, [0.0; 2], 30, true);
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| event.candidate == wide_id));
        assert_eq!(
            events[0].delivery,
            GestureDelivery::Begin { delta: [0.0; 2] }
        );
        assert_eq!(events[1].delivery, GestureDelivery::End);
        assert_eq!(arena.sequence(id).unwrap().max_excursion, 20.0);
    }

    #[test]
    fn capacity_and_physical_keys_keep_live_sequences_isolated() {
        let mut arena = GestureArena::default();
        let physical = |serial| key(1, PointerButton::Primary, serial);
        let first = physical(1);
        let second = key(2, PointerButton::Primary, 1);
        let third = key(1, PointerButton::Secondary, 3);
        let ids = [
            begin(&mut arena, first),
            begin(&mut arena, second),
            begin(&mut arena, third),
        ];
        for id in ids {
            for index in 0..CANDIDATE_CAPACITY {
                let mut handle = candidate(GestureSpec::FreeDrag { slop: 100.0 }, index);
                handle.immediate = true;
                arena.register(id, handle).unwrap();
            }
            assert_eq!(
                arena.register(id, candidate(GestureSpec::Tap, 0)),
                Err(GestureAdmissionError::Full)
            );
            let events = arena.seal(id);
            assert_eq!(events.last().unwrap().candidate, ArenaCandidateId(15));
            assert_eq!(
                events.last().unwrap().delivery,
                GestureDelivery::Begin { delta: [0.0; 2] }
            );
        }
        for index in 3..GestureArena::MAX_SEQUENCES {
            let _ = begin(&mut arena, physical(index as u64 + 10));
        }
        assert_eq!(
            arena.begin(
                physical(999),
                SeatId::PRIMARY,
                NodeId::default(),
                [0.0; 2],
                0,
                4.0
            ),
            Err(GestureAdmissionError::Full)
        );
        assert_eq!(arena.active_id(first), Some(ids[0]));
        assert_eq!(arena.active_id(second), Some(ids[1]));
        assert_eq!(arena.active_id(third), Some(ids[2]));
        let _ = arena.cancel(ids[0]);
        let replacement = begin(&mut arena, physical(999));
        assert_ne!(replacement, ids[0]);
        assert!(arena.sequence(ids[0]).is_none());
        assert_eq!(arena.active_id(second), Some(ids[1]));
        assert_eq!(arena.active_id(third), Some(ids[2]));
    }
}
