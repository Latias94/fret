use std::{
    fmt,
    iter::successors,
    num::NonZeroU64,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use bitflags::bitflags;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ChangeSource, DirtyFlags, NodeId, RoutingVerdict, ScrollDecision, ScrollSourceId, SeatId,
    TreeId, UiTree, WakeLeaseSnapshot, WakeReason,
    input::{ArenaCandidateId, GestureId, PointerSequenceKey},
    lifecycle::Transition,
    observe::InvalidationCause,
    semantics::SemanticsFlags as F,
};

/// A [`UiTree`]-issued epoch for the current occupant of a retained node slot.
/// A first occupant has the implicit [`Self::INITIAL`] epoch. Rebinding within the same
/// [`TreeId`] issues a fresh, increasing epoch while preserving the physical [`NodeId`].
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OccupantEpoch(NonZeroU64);

impl OccupantEpoch {
    /// Epoch implicitly assigned to a node's first occupant.
    pub const INITIAL: Self = Self(NonZeroU64::MIN);

    /// Returns the nonzero serial issued by the tree.
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// A physical-slot occupant credential issued by [`UiTree::occupant_id`].
/// The issuing [`TreeId`] scopes both the retained node and its epoch.
///
/// The popup owner issues a new opening generation for each presentation. The mounted
/// data runtime binds host submit grants to the authorized draft and privacy revisions.
/// The virtual adapter advances its provider generation on replacement. Accessibility
/// projections issue IDs for continuous logical exposure, which can span physical slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OccupantId {
    /// Identity of the tree that issued the credential.
    pub tree: TreeId,
    /// Retained slot and node generation carrying the occupant.
    pub node: NodeId,
    /// Occupancy generation within the retained slot.
    pub epoch: OccupantEpoch,
}

impl OccupantId {
    /// Checks the issuing tree and the current occupant in constant time.
    pub fn is_live_in(&self, tree: &UiTree) -> bool {
        self.tree == tree.id() && tree.occupant_epoch(self.node) == Some(self.epoch)
    }
}

// Slotmap generations are odd. Rotated external IDs use the even space below the
// synthetic top bit, with 0 and 1 reserved for the AccessKit envelope.
pub(crate) const SEMANTICS_GENERATION_BIT: u64 = 1 << 32;

#[derive(Debug)]
struct OccupantRecord {
    epoch: OccupantEpoch,
    semantics_id: u64,
}

#[derive(Debug)]
pub(crate) struct OccupantTable {
    by_node: FxHashMap<NodeId, OccupantRecord>,
    by_semantics_id: FxHashMap<u64, NodeId>,
    last_epoch: NonZeroU64,
    next_semantic_serial: u64,
}

impl Default for OccupantTable {
    fn default() -> Self {
        Self {
            by_node: FxHashMap::default(),
            by_semantics_id: FxHashMap::default(),
            last_epoch: NonZeroU64::MIN,
            next_semantic_serial: 2,
        }
    }
}

impl OccupantTable {
    pub(crate) fn epoch(&self, node: NodeId) -> OccupantEpoch {
        self.by_node
            .get(&node)
            .map_or(OccupantEpoch::INITIAL, |record| record.epoch)
    }

    pub(crate) fn semantics_id(&self, node: NodeId) -> u64 {
        self.by_node
            .get(&node)
            .map_or_else(|| node.semantics_id(), |record| record.semantics_id)
    }

    pub(crate) fn node_for_semantics_id(&self, id: u64) -> Option<NodeId> {
        self.by_semantics_id.get(&id).copied()
    }

    pub(crate) fn advance(&mut self, node: NodeId) -> OccupantEpoch {
        assert!(
            self.last_epoch.get() < u64::MAX,
            "occupant epoch space exhausted"
        );
        self.last_epoch = self.last_epoch.saturating_add(1);
        let epoch = OccupantEpoch(self.last_epoch);
        self.assign_semantics_id(node, epoch);
        epoch
    }

    pub(crate) fn rotate_semantic_id(&mut self, node: NodeId) {
        self.assign_semantics_id(node, self.epoch(node));
    }

    fn assign_semantics_id(&mut self, node: NodeId, epoch: OccupantEpoch) {
        let serial = self.next_semantic_serial;
        assert!(serial <= u64::MAX >> 2, "semantic ID space exhausted");
        self.next_semantic_serial += 1;

        let low_bits = SEMANTICS_GENERATION_BIT - 1;
        let semantics_id = (serial & low_bits) | ((serial & !low_bits) << 1);
        if let Some(previous) = self.by_node.insert(
            node,
            OccupantRecord {
                epoch,
                semantics_id,
            },
        ) {
            self.by_semantics_id.remove(&previous.semantics_id);
        }
        self.by_semantics_id.insert(semantics_id, node);
    }

    pub(crate) fn remove(&mut self, node: NodeId) {
        if let Some(record) = self.by_node.remove(&node) {
            self.by_semantics_id.remove(&record.semantics_id);
        }
    }
}

/// Boundaries of a frame, in execution order within the owning tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStage {
    /// Refreshes the target surface as needed and resolves input using the current clock sample.
    InputArbitration,
    /// Publishes staged state and intents atomically, then delivers host effects.
    Publication,
    /// Applies projections before layout and advances paint-only motion once per frame epoch.
    LayoutAndMotion,
    /// Reads the settled tree for paint, accessibility, and host presentation.
    ProjectionAndPresent,
}

/// Caller-supplied clock sample shared by the presenting roots of one tree frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameClockSample {
    /// Host frame serial shared by stage and surface calls for this tree.
    pub frame_epoch: u64,
    /// Caller-supplied elapsed step in seconds. Monotonic presenters use this for Sim.
    pub dt_seconds: f32,
    /// Monotonic time in nanoseconds from the caller's clock domain.
    pub monotonic_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// Earliest scheduling work the host must service for retained state.
pub enum WakeDemand {
    #[default]
    /// No wake requested by the retained runtime.
    Parked,
    /// Schedule another frame while continuous work remains active.
    ContinuousFrame,
    /// An absolute deadline in the same time domain as [`FrameClockSample::monotonic_ns`].
    OneShotDeadline {
        /// Absolute nanosecond deadline in the host's monotonic clock domain.
        deadline_ns: u64,
    },
}

impl WakeDemand {
    /// Returns the absolute deadline when this demand is a one-shot wake.
    pub fn deadline_ns(self) -> Option<u64> {
        match self {
            Self::OneShotDeadline { deadline_ns } => Some(deadline_ns),
            _ => None,
        }
    }

    /// Continuous work takes precedence over the earliest outstanding deadline.
    #[must_use]
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::ContinuousFrame, _) | (_, Self::ContinuousFrame) => Self::ContinuousFrame,
            (Self::Parked, demand) | (demand, Self::Parked) => demand,
            (
                Self::OneShotDeadline { deadline_ns: left },
                Self::OneShotDeadline { deadline_ns: right },
            ) => Self::OneShotDeadline {
                deadline_ns: left.min(right),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Effective scheduling request for one presenting surface.
pub struct SurfaceWakeDemand {
    /// Root whose retained work was evaluated.
    pub surface_root: NodeId,
    /// Wake to apply to this surface's host scheduling.
    pub demand: WakeDemand,
}

/// The effective work contributed by one retained scheduler producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EffectiveWakeSource {
    /// Occupancy that owns the work, when scoped to a node.
    pub owner: Option<OccupantId>,
    /// Category of the producer that requested the wake.
    pub reason: WakeReason,
    /// Wake requested by this producer.
    pub demand: WakeDemand,
}

/// The leases and built-in producers used to decide a surface's wake demand.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SurfaceWakeSnapshot {
    /// Host timestamp used to evaluate leases, in monotonic nanoseconds.
    pub monotonic_ns: u64,
    /// Combined demand for the presenting root.
    pub wake: SurfaceWakeDemand,
    /// Effective scheduler producers observed on this surface.
    pub sources: Vec<EffectiveWakeSource>,
    /// Active retained leases contributing to the decision.
    pub leases: Vec<WakeLeaseSnapshot>,
}

/// Fixed-size decision records for stage-boundary observers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDiagnosticRecord {
    /// Records an input arbitration result on a particular surface.
    RoutingVerdict {
        /// Presenting root that received the dispatch.
        surface_root: NodeId,
        /// Seat resolved by the input route.
        seat: SeatId,
        /// Handling or blocking decision returned by the route.
        verdict: RoutingVerdict,
    },
    /// Records evaluation of a scroll axis at a candidate target.
    ScrollDecision {
        /// Node whose scroll eligibility or ownership was evaluated.
        node: NodeId,
        /// Physical scroll sequence supplying the delta.
        source: ScrollSourceId,
        /// Axis index, with zero horizontal and one vertical.
        axis: u8,
        /// Decision for that axis at this node.
        decision: ScrollDecision,
    },
    /// Records the winning candidate for a physical gesture.
    GestureClaim {
        /// Physical press credential for the gesture.
        key: PointerSequenceKey,
        /// Arena generation that owns the sequence.
        gesture: GestureId,
        /// Candidate selected to receive the gesture.
        candidate: ArenaCandidateId,
    },
    /// Records replacement or retirement of a retained slot's occupant.
    OccupantRetired {
        /// Node slot whose occupancy changed.
        node: NodeId,
        /// Epoch that ceased to be current.
        old_epoch: OccupantEpoch,
        /// Epoch published for the slot after retirement.
        new_epoch: OccupantEpoch,
    },
    /// Records the disposition of a staged data publication.
    PublicationBatch {
        /// Serial assigned to the attempt by the data owner.
        batch_id: u64,
        /// Whether the publication batch committed.
        committed: bool,
        /// Count of mounts rejected by the publication attempt.
        rejected_mounts: usize,
    },
    /// Records the combined scheduling demand for a surface.
    WakeDecision {
        /// Root whose producers were evaluated.
        surface_root: NodeId,
        /// Effective request to the host scheduler.
        demand: WakeDemand,
    },
}

/// Observer of ordered, bounded decision batches at frame stage boundaries.
pub trait FrameDiagnosticSink: Send + Sync {
    /// Receives a sealed stage batch in decision order. The callback may reenter diagnostics.
    fn on_stage_boundary(
        &self,
        _tree: TreeId,
        _frame_epoch: u64,
        _stage: FrameStage,
        _records: &[FrameDiagnosticRecord],
    ) {
    }

    /// Receives the batch and the number of records dropped since the previous stage boundary.
    /// The default forwards the kept records to [`Self::on_stage_boundary`].
    fn on_stage_boundary_with_dropped(
        &self,
        tree: TreeId,
        frame_epoch: u64,
        stage: FrameStage,
        records: &[FrameDiagnosticRecord],
        _dropped: u64,
    ) {
        self.on_stage_boundary(tree, frame_epoch, stage, records);
    }
}

const FRAME_DIAGNOSTIC_LIMIT: usize = 1024;

#[derive(Debug)]
pub(crate) struct BoundaryBuffer<Record, Summary>(Mutex<PendingBoundary<Record, Summary>>);

#[derive(Debug)]
pub(crate) struct PendingBoundary<Record, Summary> {
    pub(crate) records: Vec<Record>,
    pub(crate) summary: Summary,
}

impl<Record, Summary: Default> Default for BoundaryBuffer<Record, Summary> {
    fn default() -> Self {
        Self(Mutex::new(PendingBoundary {
            records: Vec::new(),
            summary: Summary::default(),
        }))
    }
}

impl<Record, Summary> BoundaryBuffer<Record, Summary> {
    pub(crate) fn get_mut(&mut self) -> &mut PendingBoundary<Record, Summary> {
        self.0.get_mut().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, PendingBoundary<Record, Summary>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn seal<Output>(
        &self,
        take_summary: impl FnOnce(&mut Summary) -> Output,
    ) -> (SealedBoundary<'_, Record, Summary>, Output) {
        let mut pending = self.lock();
        let summary = take_summary(&mut pending.summary);
        let records = std::mem::take(&mut pending.records);
        (
            SealedBoundary {
                buffer: self,
                records,
            },
            summary,
        )
    }
}

#[derive(Debug)]
pub(crate) struct SealedBoundary<'a, Record, Summary> {
    buffer: &'a BoundaryBuffer<Record, Summary>,
    pub(crate) records: Vec<Record>,
}

impl<Record, Summary> Drop for SealedBoundary<'_, Record, Summary> {
    fn drop(&mut self) {
        if self.records.capacity() == 0 {
            return;
        }
        self.records.clear();
        let mut pending = self.buffer.lock();
        if pending.records.is_empty() && pending.records.capacity() < self.records.capacity() {
            std::mem::swap(&mut pending.records, &mut self.records);
        }
    }
}

pub(crate) struct DiagnosticBuffer {
    sink: Arc<dyn FrameDiagnosticSink>,
    pending: BoundaryBuffer<FrameDiagnosticRecord, u64>,
}

impl fmt::Debug for DiagnosticBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiagnosticBuffer").finish_non_exhaustive()
    }
}

impl UiTree {
    /// Samples the host clock for frame diagnostics and absolute interaction deadlines.
    /// The frame driver resolves due shortcuts at publication.
    pub fn sample_frame_time(&mut self, monotonic_ns: u64) {
        let now = self
            .frame_monotonic_ns
            .map_or(monotonic_ns, |old| old.max(monotonic_ns));
        if self.frame_monotonic_ns.is_none() {
            self.tooltips.rebase_clock(now);
            self.anchor_motion_delays(now);
        }
        self.frame_monotonic_ns = Some(now);
        self.sample_keymap_time(now);
    }

    /// The latest injected host clock sample, or the caller-driven motion time for elapsed presenters.
    pub fn frame_monotonic_ns(&self) -> u64 {
        self.frame_monotonic_ns
            .unwrap_or_else(|| u64::try_from(self.motion_time().as_nanos()).unwrap_or(u64::MAX))
    }

    fn visit_builtin_wake(
        &self,
        root: NodeId,
        now: u64,
        mut visit: impl FnMut(WakeReason, Option<NodeId>, WakeDemand) -> bool,
    ) {
        use WakeDemand::OneShotDeadline;

        if self.any_surface_motion(root, now, &mut visit) {
            return;
        }
        for node in self.anim_frame_requests_on(root) {
            visit(
                WakeReason::ExternalFrameRequest,
                Some(node),
                OneShotDeadline { deadline_ns: now },
            );
        }
        if self.has_revoked_transfer_drags_on(root) {
            visit(
                WakeReason::TransferRevocation,
                None,
                OneShotDeadline { deadline_ns: now },
            );
        }
        if let Some(seconds) = self.caret_redraw_after(root) {
            visit(
                WakeReason::Caret,
                self.focused(),
                OneShotDeadline {
                    deadline_ns: now.saturating_add((f64::from(seconds) * 1e9).ceil() as u64),
                },
            );
        }
        if let Some((node, deadline_ns)) = self.tooltip_wake(root, now) {
            visit(WakeReason::Tooltip, node, OneShotDeadline { deadline_ns });
        }
        for (reason, deadline) in [
            (WakeReason::SafeCorridor, self.safe_corridor_wake(root, now)),
            (WakeReason::SpringLoad, self.spring_load_wake(root, now)),
            (
                WakeReason::GamepadRepeat,
                self.gamepad_repeat_wake(root, now),
            ),
        ] {
            if let Some(deadline_ns) = deadline {
                visit(reason, None, OneShotDeadline { deadline_ns });
            }
        }
        if let Some(deadline_ns) = self.shortcut_wake_deadline(root, now) {
            visit(
                WakeReason::ShortcutChord,
                Some(root),
                OneShotDeadline { deadline_ns },
            );
        }
    }

    /// Samples the remaining work for a presenting root using the caller's clock.
    pub fn surface_wake_demand(
        &self,
        surface_root: NodeId,
        monotonic_ns: u64,
    ) -> SurfaceWakeDemand {
        let mut demand = WakeDemand::Parked;
        if self.kind(surface_root).is_some() {
            self.visit_builtin_wake(surface_root, monotonic_ns, |_, _, next| {
                demand = demand.combine(next);
                demand == WakeDemand::ContinuousFrame
            });
            if demand != WakeDemand::ContinuousFrame {
                demand = demand.combine(self.registered_wake_demand(surface_root, monotonic_ns));
            }
        }
        SurfaceWakeDemand {
            surface_root,
            demand,
        }
    }

    /// Inspects the same effective producers used by [`Self::surface_wake_demand`].
    pub fn surface_wake_snapshot(
        &self,
        surface_root: NodeId,
        monotonic_ns: u64,
    ) -> Option<SurfaceWakeSnapshot> {
        self.kind(surface_root)?;
        let mut sources = Vec::new();
        let mut demand = WakeDemand::Parked;
        self.visit_builtin_wake(surface_root, monotonic_ns, |reason, node, next| {
            sources.push(EffectiveWakeSource {
                owner: node.and_then(|node| self.occupant_id(node)),
                reason,
                demand: next,
            });
            demand = demand.combine(next);
            false
        });
        sources.sort_by_key(|source| (source.owner.map(|owner| owner.node), source.reason));
        let leases: Vec<_> = self.wake_leases_at(surface_root, monotonic_ns).collect();
        for lease in &leases {
            demand = demand.combine(lease.lease.demand);
        }
        Some(SurfaceWakeSnapshot {
            monotonic_ns,
            wake: SurfaceWakeDemand {
                surface_root,
                demand,
            },
            sources,
            leases,
        })
    }

    /// Computes the surface wake demand and stages the scheduling decision for diagnostics.
    pub fn record_surface_wake(
        &mut self,
        surface_root: NodeId,
        monotonic_ns: u64,
    ) -> SurfaceWakeDemand {
        let wake = self.surface_wake_demand(surface_root, monotonic_ns);
        self.record_diagnostic(FrameDiagnosticRecord::WakeDecision {
            surface_root,
            demand: wake.demand,
        });
        wake
    }

    /// Enables, replaces, or disables diagnostics. Replacing the sink clears pending records.
    pub fn set_diagnostic_sink(&mut self, sink: Option<Arc<dyn FrameDiagnosticSink>>) {
        self.diagnostics = sink.map(|sink| DiagnosticBuffer {
            sink,
            pending: BoundaryBuffer::default(),
        });
    }

    /// Borrows the diagnostic sink when observation is enabled.
    pub fn diagnostic_sink(&self) -> Option<&Arc<dyn FrameDiagnosticSink>> {
        self.diagnostics.as_ref().map(|buffer| &buffer.sink)
    }

    /// Stages a record if enabled. Keeps the first 1,024 and counts subsequent drops.
    pub fn record_diagnostic(&mut self, record: FrameDiagnosticRecord) {
        if let Some(buffer) = &mut self.diagnostics {
            let pending = buffer.pending.get_mut();
            if pending.records.len() < FRAME_DIAGNOSTIC_LIMIT {
                pending.records.push(record);
            } else {
                pending.summary = pending.summary.saturating_add(1);
            }
        }
    }

    /// Delivers invalidations and the sealed diagnostic batch at a settled stage boundary.
    /// Batches are detached before application callbacks. A panic does not replay them.
    pub fn flush_diagnostics(&self, frame_epoch: u64, stage: FrameStage) {
        let diagnostics = self
            .diagnostics
            .as_ref()
            .map(|buffer| (&buffer.sink, buffer.pending.seal(std::mem::take)));
        self.flush_observer_invalidations();
        if let Some((sink, (batch, dropped))) = diagnostics {
            sink.on_stage_boundary_with_dropped(
                self.id(),
                frame_epoch,
                stage,
                &batch.records,
                dropped,
            );
        }
    }
}

bitflags! {
    /// Interaction and appearance states of a retained node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PseudoState: u32 {
        /// A pointer is hovering the node on an admitted route.
        const HOVERED       = 1 << 0;
        /// A press or other activation is in progress.
        const ACTIVE        = 1 << 1;
        /// The node holds focus.
        const FOCUSED       = 1 << 2;
        /// The node holds focus and should show modality-sensitive focus feedback.
        const FOCUS_VISIBLE = 1 << 3;
        /// The node is effectively disabled, including inherited disablement.
        const DISABLED      = 1 << 4;
        /// The node lies on an accepted drag-over route.
        const DRAG_OVER     = 1 << 5;
        /// A controller projects a checked value.
        const CHECKED       = 1 << 6;
        /// The item belongs to the current selection.
        const SELECTED      = 1 << 7;
        /// The node or a descendant holds focus.
        const FOCUS_WITHIN  = 1 << 8;
        /// Validation marked the value or interaction invalid.
        const INVALID       = 1 << 9;
        /// The node may be observed or selected but cannot be edited.
        const READ_ONLY     = 1 << 10;
        /// The controller projects a mixed or indeterminate value.
        const INDETERMINATE = 1 << 11;
        /// The controller or disclosure is open.
        const OPEN          = 1 << 12;
        /// The node is retained for exit presentation after interaction retirement.
        const EXITING       = 1 << 13;
        /// A seat has engaged the node's active interaction.
        const ENGAGED       = 1 << 14;
        /// The node or a descendant has focus-visible state.
        const FOCUS_VISIBLE_WITHIN = 1 << 15;
        /// Presence is at the starting edge of a transition.
        const STARTING      = 1 << 16;
        /// Presence is at the ending edge of a transition.
        const ENDING        = 1 << 17;
        /// A controller or editor projects an empty value.
        const EMPTY         = 1 << 18;
        /// The editor is displaying its placeholder.
        const PLACEHOLDER_SHOWN = 1 << 19;
        /// A controller or drag route projects active dragging.
        const DRAGGING      = 1 << 20;
        /// A controller projects an active resize.
        const RESIZING      = 1 << 21;
    }
}

use PseudoState as P;

/// A retained selector state and the interaction that produced it.
#[derive(Debug, Clone, Copy)]
pub struct PseudoChange {
    /// Effective pseudo-state bits after the watched change.
    pub state: PseudoState,
    /// Device or application source and seat that produced the update.
    pub origin: (ChangeSource, SeatId),
}

#[derive(Debug, Default)]
pub(crate) struct PseudoWatch {
    pub(crate) states: PseudoState,
    pub(crate) pending: SmallVec<[PseudoChange; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttrKeyId(u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttrValId(u32);

/// Identifies an owner of runtime state attributes within a [`UiTree`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AttrChannel(u32);

impl AttrChannel {
    /// Default attribute owner for callers using the unscoped attribute methods.
    pub const DEFAULT: Self = Self(0);
    pub(crate) const PLACEMENT: Self = Self(1);
    const VISUAL: Self = Self(2);
}

const VISUAL_STATES: [(P, &str); 8] = [
    (P::HOVERED, "data-visual-hover"),
    (P::FOCUS_WITHIN, "data-visual-focus-within"),
    (P::FOCUS_VISIBLE_WITHIN, "data-visual-focus-visible-within"),
    (P::SELECTED, "data-visual-selected"),
    (P::OPEN, "data-visual-open"),
    (P::INVALID, "data-visual-invalid"),
    (P::DISABLED, "data-visual-disabled"),
    (P::ACTIVE, "data-visual-active"),
];

#[derive(Debug, Default)]
pub(crate) struct VisualLinks {
    sources: FxHashMap<NodeId, SmallVec<[(NodeId, P); 1]>>,
    targets: FxHashMap<NodeId, (NodeId, usize)>,
    paused: FxHashMap<NodeId, FxHashSet<NodeId>>,
}

impl UiTree {
    /// Copies selected source states to the target's `data-visual-*` selector attributes.
    /// Each target has one source. Interaction and semantic state stay with the source.
    pub fn bind_visual_state(&mut self, source: NodeId, target: NodeId, states: P) {
        if source == target || !self.links.contains_key(source) || !self.links.contains_key(target)
        {
            return;
        }
        let states = states
            & VISUAL_STATES
                .into_iter()
                .fold(P::empty(), |mask, (bit, _)| mask | bit);
        if let Some(&(previous, index)) = self.visual_links.targets.get(&target)
            && previous == source
            && self.visual_links.sources[&source][index].1 == states
        {
            return;
        }
        self.unbind_visual_state(target);
        if states.is_empty() {
            return;
        }
        let targets = self.visual_links.sources.entry(source).or_default();
        self.visual_links
            .targets
            .insert(target, (source, targets.len()));
        targets.push((target, states));
        self.project_visual_states(target, states, self.pseudo_state(source));
    }

    /// Releases the target's visual link and the attributes it owns.
    pub fn unbind_visual_state(&mut self, target: NodeId) {
        if self.detach_visual_state(target) {
            self.refresh_visual_state(target);
        }
    }

    fn detach_visual_state(&mut self, target: NodeId) -> bool {
        let Some((source, index)) = self.visual_links.targets.remove(&target) else {
            return false;
        };
        let Some(targets) = self.visual_links.sources.get_mut(&source) else {
            return true;
        };
        targets.swap_remove(index);
        if let Some(&(moved, _)) = targets.get(index)
            && let Some(target) = self.visual_links.targets.get_mut(&moved)
        {
            target.1 = index;
        }
        if targets.is_empty() {
            self.visual_links.sources.remove(&source);
        }
        true
    }

    pub(crate) fn remove_visual_links(&mut self, id: NodeId) {
        self.detach_visual_state(id);
        self.visual_links.paused.remove(&id);
        if let Some(targets) = self.visual_links.sources.remove(&id) {
            for (target, _) in targets {
                self.visual_links.targets.remove(&target);
                self.refresh_visual_state(target);
            }
        }
    }

    pub(crate) fn resume_visual_subtree(&mut self, root: NodeId) {
        if let Some(targets) = self.visual_links.paused.remove(&root) {
            for target in targets {
                self.refresh_visual_state(target);
            }
        }
    }

    fn defer_visual_state(&mut self, target: NodeId) -> bool {
        if self.visual_links.paused.is_empty() {
            return false;
        }
        let root = successors(Some(target), |&node| self.parent(node))
            .find(|node| self.visual_links.paused.contains_key(node));
        if let Some(pending) = root.and_then(|root| self.visual_links.paused.get_mut(&root)) {
            pending.insert(target);
            return true;
        }
        false
    }

    fn refresh_visual_state(&mut self, target: NodeId) {
        if self.kind(target).is_none() || self.defer_visual_state(target) {
            return;
        }
        self.clear_state_attr_channel(target, AttrChannel::VISUAL);
        if let Some(&(source, index)) = self.visual_links.targets.get(&target) {
            let (_, states) = self.visual_links.sources[&source][index];
            self.project_visual_states(target, states, self.pseudo_state(source));
        }
    }

    fn update_visual_targets(&mut self, source: NodeId, changed: P, state: P) {
        let count = self
            .visual_links
            .sources
            .get(&source)
            .map_or(0, SmallVec::len);
        for index in 0..count {
            let (target, states) = self.visual_links.sources[&source][index];
            if changed.intersects(states) {
                self.project_visual_states(target, changed & states, state);
            }
        }
    }

    fn project_visual_states(&mut self, target: NodeId, mask: P, state: P) {
        if self.defer_visual_state(target) {
            return;
        }
        for (bit, name) in VISUAL_STATES {
            if mask.contains(bit) {
                self.set_state_attr(
                    target,
                    AttrChannel::VISUAL,
                    name,
                    state.contains(bit).then_some("true"),
                );
            }
        }
    }
}

pub(crate) type StateAttrs = SmallVec<[(AttrKeyId, AttrValId, AttrChannel); 4]>;
pub(crate) type StateAttrWatch = SmallVec<[AttrKeyId; 4]>;

#[derive(Debug, Default)]
pub(crate) struct StateAttrNames {
    keys: FxHashMap<SmolStr, AttrKeyId>,
    values: FxHashMap<SmolStr, AttrValId>,
    text: Vec<SmolStr>,
    channels: FxHashMap<SmolStr, AttrChannel>,
}

impl StateAttrNames {
    fn key(&mut self, name: &str) -> AttrKeyId {
        self.keys.get(name).copied().unwrap_or_else(|| {
            let id = AttrKeyId(self.keys.len() as u32);
            self.keys.insert(name.into(), id);
            id
        })
    }

    fn value(&mut self, text: &str) -> AttrValId {
        self.values.get(text).copied().unwrap_or_else(|| {
            let id = AttrValId(self.text.len() as u32);
            let text = SmolStr::new(text);
            self.values.insert(text.clone(), id);
            self.text.push(text);
            id
        })
    }
}

impl UiTree {
    /// Returns the stable, tree-local channel for a named controller or controller instance.
    pub fn intern_state_attr_channel(&mut self, name: &str) -> AttrChannel {
        let channels = &mut self.state_attr_names.channels;
        channels.get(name).copied().unwrap_or_else(|| {
            let id = AttrChannel(channels.len() as u32 + 3);
            channels.insert(name.into(), id);
            id
        })
    }

    /// Sets or clears one channel's value for a key. Returns whether its entry changed.
    pub fn set_state_attr(
        &mut self,
        id: NodeId,
        channel: AttrChannel,
        key: &str,
        value: Option<&str>,
    ) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        let names = &mut self.state_attr_names;
        let (key, value) = match value {
            Some(value) => (names.key(key), Some(names.value(value))),
            None => {
                let Some(&key) = names.keys.get(key) else {
                    return false;
                };
                (key, None)
            }
        };
        if let Some(attrs) = self.state_attrs.get_mut(id) {
            let index = attrs
                .iter()
                .position(|&(attr, _, owner)| attr == key && owner == channel);
            if index.map(|index| attrs[index].1) == value {
                return false;
            }
            if let Some(index) = index {
                attrs.remove(index);
            }
            if let Some(value) = value {
                attrs.push((key, value, channel));
            } else if attrs.is_empty() {
                self.state_attrs.remove(id);
            }
        } else if let Some(value) = value {
            self.state_attrs
                .insert(id, smallvec::smallvec![(key, value, channel)]);
        } else {
            return false;
        }
        if self
            .state_attr_watches
            .get(id)
            .is_some_and(|keys| keys.contains(&key))
        {
            self.state_attr_dirty.insert(id);
        }
        true
    }

    /// Removes all values owned by `channel` on this node.
    pub fn clear_state_attr_channel(&mut self, id: NodeId, channel: AttrChannel) -> bool {
        self.retain_state_attr_channel(id, channel, &[])
    }

    /// Removes this channel's attributes except the named keys, returning whether anything changed.
    pub fn retain_state_attr_channel(
        &mut self,
        id: NodeId,
        channel: AttrChannel,
        keep: &[&str],
    ) -> bool {
        let Some(attrs) = self.state_attrs.get_mut(id) else {
            return false;
        };
        let watched = self.state_attr_watches.get(id);
        let previous = attrs.len();
        let mut dirty = false;
        attrs.retain(|(key, _, owner)| {
            let remove = *owner == channel
                && !keep
                    .iter()
                    .any(|name| self.state_attr_names.keys.get(*name) == Some(key));
            dirty |= remove && watched.is_some_and(|keys| keys.contains(key));
            !remove
        });
        let changed = previous != attrs.len();
        if attrs.is_empty() {
            self.state_attrs.remove(id);
        }
        if dirty {
            self.state_attr_dirty.insert(id);
        }
        changed
    }

    pub(crate) fn project_layer_open(&mut self, id: NodeId) {
        let open = !self.pseudo_state(id).intersects(P::ENDING | P::EXITING);
        self.set_state_attr(
            id,
            AttrChannel::PLACEMENT,
            "data-popup-open",
            open.then_some("true"),
        );
    }

    /// Returns the most recently changed value for a key among its remaining owners.
    pub fn state_attr(&self, id: NodeId, key: &str) -> Option<&str> {
        let key = *self.state_attr_names.keys.get(key)?;
        let &(_, value, _) = self
            .state_attrs
            .get(id)?
            .iter()
            .rfind(|entry| entry.0 == key)?;
        Some(self.state_attr_names.text[value.0 as usize].as_str())
    }

    /// Tests all owners of a key. `None` tests for presence.
    pub fn state_attr_matches(&self, id: NodeId, key: &str, value: Option<&str>) -> bool {
        let Some(attrs) = self.state_attrs.get(id) else {
            return false;
        };
        let names = &self.state_attr_names;
        let Some(&key) = names.keys.get(key) else {
            return false;
        };
        let value = match value {
            Some(text) => match names.values.get(text) {
                Some(&value) => Some(value),
                None => return false,
            },
            None => None,
        };
        attrs
            .iter()
            .any(|&(attr, current, _)| attr == key && value.is_none_or(|value| current == value))
    }

    /// Replaces the runtime state attribute keys used by this node's selectors.
    pub fn watch_state_attrs<'a>(&mut self, id: NodeId, keys: impl IntoIterator<Item = &'a str>) {
        if self.kind(id).is_none() {
            return;
        }
        let mut watched = StateAttrWatch::new();
        for key in keys {
            let key = self.state_attr_names.key(key);
            if !watched.contains(&key) {
                watched.push(key);
            }
        }
        if watched.is_empty() {
            self.state_attr_watches.remove(id);
            self.state_attr_dirty.remove(&id);
        } else {
            self.state_attr_watches.insert(id, watched);
        }
    }

    /// Drains nodes with a changed watched attribute. Multiple writes to a node coalesce.
    pub fn drain_state_attr_changes(
        &mut self,
        matches: impl FnMut(&NodeId) -> bool,
    ) -> impl Iterator<Item = NodeId> {
        self.state_attr_dirty.extract_if(matches)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FocusWithin {
    focused: usize,
    visible: usize,
}

pub(crate) const SEMANTIC_STATES: [(P, F); 7] = [
    (P::DISABLED, F::DISABLED),
    (P::READ_ONLY, F::READ_ONLY),
    (P::CHECKED, F::CHECKED),
    (P::SELECTED, F::SELECTED),
    (P::INDETERMINATE, F::MIXED),
    (P::OPEN, F::EXPANDED),
    (P::INVALID, F::INVALID),
];

const INHERITED: P = P::DISABLED.union(P::READ_ONLY);
const FROM_SOURCES: P = INHERITED
    .union(P::CHECKED)
    .union(P::SELECTED)
    .union(P::INDETERMINATE)
    .union(P::OPEN)
    .union(P::INVALID);
const SEMANTIC: P = FROM_SOURCES.union(P::FOCUSED).union(P::EXITING);

impl UiTree {
    /// Whether the node is retained inside a paint-only exit.
    pub fn is_exiting_subtree(&self, id: NodeId) -> bool {
        self.is_exiting_snapshot(id)
            || successors(Some(id), |&node| self.parent(node))
                .any(|node| self.pseudo_state(node).contains(P::EXITING))
    }

    /// Tracks changes to the state bits used by an authored selector on this node.
    pub fn watch_pseudo(&mut self, id: NodeId, states: PseudoState) {
        if states.is_empty() {
            self.pseudo_watches.remove(id);
        } else if self.kind(id).is_some()
            && let Some(watch) = self.pseudo_watches.entry(id)
        {
            watch.or_default().states = states;
        }
    }

    pub(crate) fn write_focus_pseudo(&mut self, id: NodeId, focus: PseudoState) {
        let mask = P::FOCUSED | P::FOCUS_VISIBLE | P::ENGAGED;
        let state = (self.pseudo_state(id) - mask) | (focus & mask);
        self.write_pseudo(id, state);
    }

    pub(crate) fn enter_layer_exit_state(&mut self, root: NodeId) {
        let state = (self.pseudo_state(root) - P::STARTING) | P::EXITING | P::ENDING;
        self.write_pseudo(root, state);
    }

    /// Sets local state. Authored semantics and ancestor state can also contribute effective bits.
    /// `FOCUS_WITHIN` and `FOCUS_VISIBLE_WITHIN` follow the focus of all seats.
    pub fn set_pseudo_state(&mut self, id: NodeId, flags: P, enabled: bool) {
        self.set_local_pseudo(id, flags, enabled);
    }

    /// Sets a control's checked or mixed state in one update.
    pub fn set_check_state(&mut self, id: NodeId, checked: Option<bool>) {
        let state = match checked {
            Some(true) => P::CHECKED,
            Some(false) => P::empty(),
            None => P::INDETERMINATE,
        };
        self.set_local_pseudo_mask(id, P::CHECKED | P::INDETERMINATE, state);
    }

    pub(crate) fn set_local_pseudo(&mut self, id: NodeId, flags: P, enabled: bool) -> bool {
        self.set_local_pseudo_mask(id, flags, if enabled { flags } else { P::empty() })
    }

    fn set_local_pseudo_mask(&mut self, id: NodeId, mask: P, enabled: P) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        let sourced = mask & FROM_SOURCES;
        let transient = mask - FROM_SOURCES - P::FOCUS_WITHIN - P::FOCUS_VISIBLE_WITHIN;
        let mut state = (self.pseudo_state(id) - transient) | (enabled & transient);

        let mut local_changed = false;
        if !sourced.is_empty() {
            let previous = self.local_pseudo.get(id).copied().unwrap_or_default();
            let local = (previous - sourced) | (enabled & sourced);
            local_changed = local != previous;
            if local_changed {
                if local.is_empty() {
                    self.local_pseudo.remove(id);
                } else {
                    self.local_pseudo.insert(id, local);
                }
                state = self.resolve_pseudo_sources(id, state);
            }
        }
        let changed = self.update_pseudo(id, state);
        self.retire_pseudo_input(id, changed);
        local_changed || !changed.is_empty()
    }

    pub(crate) fn locally_disabled(&self, id: NodeId) -> bool {
        self.pseudo_state(id).contains(P::DISABLED)
            && (self
                .local_pseudo
                .get(id)
                .is_some_and(|p| p.contains(P::DISABLED))
                || self
                    .authored_semantics(id)
                    .is_some_and(|s| s.flags.contains(F::DISABLED)))
    }

    pub(crate) fn state_parent(&self, id: NodeId) -> Option<NodeId> {
        self.portal_parent(id)
            .or_else(|| self.layers.surface(id))
            .or_else(|| self.route_parent(id))
    }

    pub(crate) fn state_parent_changed(&mut self, id: NodeId, previous: Option<NodeId>) {
        let count = self.focus_within.get(id).copied().unwrap_or_default();
        self.move_focus_counts(previous, self.state_parent(id), count);
        let changed = self.refresh_pseudo_sources(id);
        if changed.contains(P::READ_ONLY) {
            if self.pseudo_state(id).contains(P::READ_ONLY) {
                self.on_lifecycle_transition(Transition::NodeReadOnly(id));
            } else {
                self.resume_read_only_edits(id);
            }
        }
    }

    pub(crate) fn refresh_pseudo_sources(&mut self, id: NodeId) -> P {
        self.update_pseudo(id, self.resolve_pseudo_sources(id, self.pseudo_state(id)))
    }

    pub(crate) fn refresh_text_pseudo(&mut self, id: NodeId) {
        let changed = self.refresh_pseudo_sources(id);
        self.retire_pseudo_input(id, changed);
    }

    /// Resolves a node's effective pseudo-state as if its locally authored bits in
    /// `authored_mask` were replaced by `authored_bits`, preserving inherited states,
    /// read-only text rules, open layer state, and controller state ownership without mutating the tree.
    #[must_use]
    pub fn resolve_pseudo_with_authored(
        &self,
        id: NodeId,
        authored_mask: P,
        authored_bits: P,
    ) -> P {
        let local = (self.local_pseudo.get(id).copied().unwrap_or_default() - authored_mask)
            | (authored_bits & authored_mask);
        self.resolve_pseudo_sources_with_local(id, self.pseudo_state(id), local, authored_mask)
    }

    fn resolve_pseudo_sources(&self, id: NodeId, state: P) -> P {
        let local = self.local_pseudo.get(id).copied().unwrap_or_default();
        self.resolve_pseudo_sources_with_local(id, state, local, P::empty())
    }

    fn resolve_pseudo_sources_with_local(
        &self,
        id: NodeId,
        state: P,
        local: P,
        skip_semantics: P,
    ) -> P {
        let mut effective = state - FROM_SOURCES;
        effective |= local;
        if let Some(semantics) = self.authored_semantics(id) {
            for (pseudo, flag) in SEMANTIC_STATES {
                if !skip_semantics.contains(pseudo) && semantics.flags.contains(flag) {
                    effective.insert(pseudo);
                }
            }
        }
        if let Some(parent) = self.state_parent(id) {
            effective |= self.pseudo_state(parent) & INHERITED;
        }
        if self.is_text_selectable(id) && !self.is_text_input(id) {
            effective.insert(P::READ_ONLY);
        }
        if self.layers.contains(id) {
            effective.insert(P::OPEN);
        }
        if let Some(control) = self.control_semantics.get(id) {
            effective = (effective - (control.owned & (FROM_SOURCES - INHERITED)))
                | (control.state & FROM_SOURCES);
        }
        effective
    }

    fn update_pseudo(&mut self, id: NodeId, state: P) -> P {
        let changed = self.write_pseudo(id, state);
        if changed.intersects(INHERITED) {
            let mut pending = SmallVec::<[NodeId; 16]>::new();
            self.push_state_children(id, &mut pending);
            while let Some(child) = pending.pop() {
                let state = self.resolve_pseudo_sources(child, self.pseudo_state(child));
                if self.write_pseudo(child, state).intersects(INHERITED) {
                    self.push_state_children(child, &mut pending);
                }
            }
        }
        changed
    }

    fn push_state_children(&self, id: NodeId, pending: &mut SmallVec<[NodeId; 16]>) {
        pending.extend(self.inline_children(id));
        pending.extend_from_slice(self.layers.roots_on(id));
    }

    fn write_pseudo(&mut self, id: NodeId, state: P) -> P {
        let changed = self.pseudo_state(id) ^ state;
        if changed.is_empty() {
            return changed;
        }
        if changed.contains(P::EXITING) && state.contains(P::EXITING) {
            self.freeze_exit_presentation(id);
        }
        if state.is_empty() {
            self.pseudo.remove(id);
        } else {
            self.pseudo.insert(id, state);
        }
        if changed.contains(P::EXITING) {
            if state.contains(P::EXITING) {
                self.visual_links.paused.entry(id).or_default();
            } else {
                self.thaw_exit_presentation(id);
                self.resume_visual_subtree(id);
            }
        }
        if changed.intersects(P::ENDING | P::EXITING) && self.layers.contains(id) {
            self.project_layer_open(id);
        }
        self.update_visual_targets(id, changed, state);
        self.pseudo_dirty.insert(id);
        let (source, seat) = self.cue_origin();
        if let Some(watch) = self.pseudo_watches.get_mut(id)
            && changed.intersects(watch.states)
        {
            watch.pending.push(PseudoChange {
                state,
                origin: (source, seat),
            });
        }
        let mut dirty = DirtyFlags::PAINT;
        dirty.set(DirtyFlags::A11Y, changed.intersects(SEMANTIC));
        self.invalidate(id, dirty, InvalidationCause::Interaction);
        if changed.contains(P::DISABLED) && !self.layers.roots_on(id).is_empty() {
            self.invalidate_paint_order();
        }
        if changed.contains(P::EXITING)
            && let Some(parent) = self.route_parent(id)
        {
            self.mark_semantics(parent);
        }
        if changed.contains(P::INVALID) && state.contains(P::INVALID) {
            let _ = self.emit_cue(
                id,
                crate::CueTrigger::Invalid,
                source,
                seat,
                self.center(id),
            );
        }
        changed
    }

    pub(crate) fn retire_pseudo_input(&mut self, id: NodeId, changed: P) -> bool {
        let input = changed & (INHERITED | P::EXITING);
        if input.is_empty() {
            return false;
        }
        let entered = self.pseudo_state(id) & input;
        let transition = if entered.contains(P::EXITING) {
            Some(Transition::NodeExiting(id))
        } else if entered.contains(P::DISABLED) {
            Some(Transition::NodeDisabled(id))
        } else if entered.contains(P::READ_ONLY) {
            Some(Transition::NodeReadOnly(id))
        } else {
            None
        };
        if let Some(transition) = transition {
            self.on_lifecycle_transition(transition);
        } else if changed.contains(P::READ_ONLY) && !self.pseudo_state(id).contains(P::READ_ONLY) {
            self.resume_read_only_edits(id);
        }
        self.invalidate_pointer_geometry();
        true
    }

    pub(crate) fn move_focus_within(
        &mut self,
        old: Option<NodeId>,
        new: Option<NodeId>,
        visible: bool,
    ) {
        self.move_focus_counts(
            old,
            new,
            FocusWithin {
                focused: 1,
                visible: usize::from(visible),
            },
        );
    }

    pub(crate) fn move_visible_focus_within(&mut self, old: Option<NodeId>, new: Option<NodeId>) {
        self.move_focus_counts(
            old,
            new,
            FocusWithin {
                focused: 0,
                visible: 1,
            },
        );
    }

    fn move_focus_counts(&mut self, old: Option<NodeId>, new: Option<NodeId>, count: FocusWithin) {
        if old == new || count == FocusWithin::default() {
            return;
        }
        let chain = |start| successors(start, |&id| self.state_parent(id));
        let mut old: SmallVec<[NodeId; 16]> = chain(old).collect();
        let mut new: SmallVec<[NodeId; 16]> = chain(new).collect();
        // A shared ancestor keeps the same count and never needs a cascade update.
        while old.last().is_some() && old.last() == new.last() {
            old.pop();
            new.pop();
        }
        for (nodes, add) in [(old, false), (new, true)] {
            for id in nodes {
                let before = self.focus_within.get(id).copied().unwrap_or_default();
                let after = if add {
                    FocusWithin {
                        focused: before.focused + count.focused,
                        visible: before.visible + count.visible,
                    }
                } else {
                    FocusWithin {
                        focused: before.focused - count.focused,
                        visible: before.visible - count.visible,
                    }
                };
                if after == FocusWithin::default() {
                    self.focus_within.remove(id);
                } else {
                    self.focus_within.insert(id, after);
                }
                let mut state = self.pseudo_state(id);
                state.set(P::FOCUS_WITHIN, after.focused > 0);
                state.set(P::FOCUS_VISIBLE_WITHIN, after.visible > 0);
                self.write_pseudo(id, state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{OnceLock, Weak},
    };

    use super::*;
    use crate::{NodeKind, NodeStyle};

    #[derive(Debug, PartialEq, Eq)]
    struct StageBatch(TreeId, u64, FrameStage, Vec<FrameDiagnosticRecord>, u64);

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<StageBatch>>);

    impl FrameDiagnosticSink for RecordingSink {
        fn on_stage_boundary_with_dropped(
            &self,
            tree: TreeId,
            epoch: u64,
            stage: FrameStage,
            records: &[FrameDiagnosticRecord],
            dropped: u64,
        ) {
            self.0
                .lock()
                .unwrap()
                .push(StageBatch(tree, epoch, stage, records.to_vec(), dropped));
        }
    }

    #[test]
    fn occupant_epochs_are_sparse_and_retire_with_semantic_ids() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let child = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let outside = tree.spawn(NodeKind::Box, NodeStyle::default());
        let initial = [root, child].map(|node| tree.occupant_id(node).unwrap());
        let semantic_ids = [root, child].map(|node| tree.semantics_id(node));
        for occupant in initial {
            assert_eq!(occupant.epoch, OccupantEpoch::INITIAL);
            assert!(occupant.is_live_in(&tree));
        }
        assert_eq!(tree.occupants.by_node.capacity(), 0);
        assert_eq!(tree.occupants.by_semantics_id.capacity(), 0);

        let mut other = UiTree::new();
        assert_eq!(other.spawn(NodeKind::Box, NodeStyle::default()), root);
        assert!(!initial[0].is_live_in(&other));

        let sink = Arc::new(RecordingSink::default());
        tree.set_diagnostic_sink(Some(sink.clone()));
        let root_epoch = tree.retire_occupant(root).unwrap();
        let rebound = [root, child].map(|node| tree.occupant_id(node).unwrap());
        assert_eq!(root_epoch, rebound[0].epoch);
        assert!(OccupantEpoch::INITIAL < root_epoch && root_epoch < rebound[1].epoch);
        assert_eq!(tree.occupant_epoch(outside), Some(OccupantEpoch::INITIAL));
        assert_eq!(tree.occupants.by_node.len(), 2);
        assert_eq!(tree.occupants.by_semantics_id.len(), 2);
        let rebound_ids = [root, child].map(|node| tree.semantics_id(node));
        for ((old, old_id), (current, current_id)) in initial
            .into_iter()
            .zip(semantic_ids)
            .zip(rebound.into_iter().zip(rebound_ids))
        {
            assert!(!old.is_live_in(&tree));
            assert!(current.is_live_in(&tree));
            assert_eq!(tree.node_for_semantics_id(old_id), None);
            assert_eq!(tree.node_for_semantics_id(current_id), Some(current.node));
        }
        tree.flush_diagnostics(1, FrameStage::Publication);

        tree.rotate_semantic_ids(root);
        let rotated_ids = [root, child].map(|node| tree.semantics_id(node));
        for ((previous, id), rotated_id) in rebound.into_iter().zip(rebound_ids).zip(rotated_ids) {
            assert!(previous.is_live_in(&tree));
            assert_eq!(tree.node_for_semantics_id(id), None);
            assert_eq!(tree.node_for_semantics_id(rotated_id), Some(previous.node));
        }
        tree.flush_diagnostics(2, FrameStage::Publication);

        let stage_batch = |epoch, old: [OccupantId; 2], new: [OccupantId; 2]| {
            StageBatch(
                tree.id(),
                epoch,
                FrameStage::Publication,
                old.into_iter()
                    .zip(new)
                    .map(|(old, new)| FrameDiagnosticRecord::OccupantRetired {
                        node: new.node,
                        old_epoch: old.epoch,
                        new_epoch: new.epoch,
                    })
                    .collect(),
                0,
            )
        };
        assert_eq!(
            *sink.0.lock().unwrap(),
            [
                stage_batch(1, initial, rebound),
                StageBatch(tree.id(), 2, FrameStage::Publication, Vec::new(), 0),
            ]
        );

        assert!(tree.remove_subtree(root));
        assert_eq!(tree.retire_occupant(root), None);
        for (occupant, id) in rebound.into_iter().zip(rotated_ids) {
            assert!(!occupant.is_live_in(&tree));
            assert_eq!(tree.occupant_epoch(occupant.node), None);
            assert_eq!(tree.node_for_semantics_id(id), None);
        }
        assert!(tree.occupants.by_node.is_empty());
        assert!(tree.occupants.by_semantics_id.is_empty());
    }

    fn publication(batch_id: u64) -> FrameDiagnosticRecord {
        FrameDiagnosticRecord::PublicationBatch {
            batch_id,
            committed: true,
            rejected_mounts: 0,
        }
    }

    #[test]
    fn diagnostics_are_opt_in_and_bounded_per_flush() {
        let mut tree = UiTree::new();
        assert!(tree.diagnostic_sink().is_none());
        let disabled = allocation_counter::measure(|| {
            tree.record_diagnostic(publication(0));
            tree.flush_diagnostics(1, FrameStage::Publication);
        });
        assert_eq!(disabled.count_total, 0);

        let sink = Arc::new(RecordingSink::default());
        tree.set_diagnostic_sink(Some(sink.clone()));
        assert!(tree.diagnostic_sink().is_some());
        tree.flush_diagnostics(1, FrameStage::InputArbitration);
        let limit = FRAME_DIAGNOSTIC_LIMIT as u64;
        for batch in 0..limit + 3 {
            tree.record_diagnostic(publication(batch));
        }
        assert_eq!(sink.0.lock().unwrap().len(), 1);
        tree.flush_diagnostics(1, FrameStage::Publication);
        tree.record_diagnostic(publication(42));
        tree.flush_diagnostics(1, FrameStage::LayoutAndMotion);
        tree.flush_diagnostics(2, FrameStage::Publication);
        tree.set_diagnostic_sink(None);
        tree.flush_diagnostics(3, FrameStage::Publication);

        let id = tree.id();
        assert_eq!(
            *sink.0.lock().unwrap(),
            [
                StageBatch(id, 1, FrameStage::InputArbitration, vec![], 0),
                StageBatch(
                    id,
                    1,
                    FrameStage::Publication,
                    (0..limit).map(publication).collect(),
                    3,
                ),
                StageBatch(id, 1, FrameStage::LayoutAndMotion, vec![publication(42)], 0),
                StageBatch(id, 2, FrameStage::Publication, vec![], 0),
            ]
        );
    }

    #[test]
    fn diagnostics_reuse_capacity_after_saturation_and_a_callback_panic() {
        struct PanicOnce(Mutex<bool>);

        impl FrameDiagnosticSink for PanicOnce {
            fn on_stage_boundary(
                &self,
                _: TreeId,
                _: u64,
                _: FrameStage,
                records: &[FrameDiagnosticRecord],
            ) {
                assert_eq!(records.len(), FRAME_DIAGNOSTIC_LIMIT);
                let should_panic = std::mem::take(&mut *self.0.lock().unwrap());
                assert!(!should_panic, "application sink failure");
            }
        }

        let mut tree = UiTree::new();
        tree.set_diagnostic_sink(Some(Arc::new(PanicOnce(Mutex::new(true)))));
        let populate = |tree: &mut UiTree| {
            for serial in 0..FRAME_DIAGNOSTIC_LIMIT as u64 + 10 {
                tree.record_diagnostic(publication(serial));
            }
        };
        populate(&mut tree);
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                tree.flush_diagnostics(1, FrameStage::Publication);
            }))
            .is_err()
        );
        let warmed = allocation_counter::measure(|| {
            for epoch in [2, 3] {
                populate(&mut tree);
                tree.flush_diagnostics(epoch, FrameStage::Publication);
            }
        });
        assert_eq!(warmed.count_total, 0);
    }

    #[test]
    fn diagnostics_allow_reentry_and_discard_a_batch_before_a_sink_panic() {
        #[derive(Default)]
        struct ReentrantSink {
            tree: OnceLock<Weak<UiTree>>,
            received: RecordingSink,
        }

        impl FrameDiagnosticSink for ReentrantSink {
            fn on_stage_boundary(
                &self,
                tree: TreeId,
                epoch: u64,
                stage: FrameStage,
                records: &[FrameDiagnosticRecord],
            ) {
                self.received
                    .on_stage_boundary_with_dropped(tree, epoch, stage, records, 0);
                if epoch == 1 && stage == FrameStage::Publication {
                    self.tree
                        .get()
                        .unwrap()
                        .upgrade()
                        .unwrap()
                        .flush_diagnostics(epoch, FrameStage::LayoutAndMotion);
                    panic!("diagnostic sink failure");
                }
            }
        }

        let mut tree = UiTree::new();
        let sink = Arc::new(ReentrantSink::default());
        tree.set_diagnostic_sink(Some(sink.clone()));
        tree.record_diagnostic(publication(1));
        let tree = Arc::new(tree);
        sink.tree.set(Arc::downgrade(&tree)).unwrap();
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                tree.flush_diagnostics(1, FrameStage::Publication);
            }))
            .is_err()
        );

        let mut tree = Arc::try_unwrap(tree).unwrap();
        tree.record_diagnostic(publication(2));
        tree.flush_diagnostics(2, FrameStage::Publication);
        let id = tree.id();
        assert_eq!(
            *sink.received.0.lock().unwrap(),
            [
                StageBatch(id, 1, FrameStage::Publication, vec![publication(1)], 0),
                StageBatch(id, 1, FrameStage::LayoutAndMotion, vec![], 0),
                StageBatch(id, 2, FrameStage::Publication, vec![publication(2)], 0),
            ]
        );
    }
}
