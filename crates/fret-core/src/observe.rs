//! Opt-in deterministic frame observations and semantic snapshots.

use std::{
    fmt,
    hash::{Hash, Hasher},
    sync::Arc,
};

use fret_render::{DrawList, Rect};
use rustc_hash::{FxHashSet, FxHasher};
use smol_str::SmolStr;

use crate::{
    DirtyFlags, NodeId, OccupantId, PseudoState, UiTree,
    semantics::{SemanticsFlags, SemanticsNode, SemanticsProperties},
    state::BoundaryBuffer,
    tree::{accessors, records},
};

records! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Cause of a change recorded for a node by the frame observer.
    pub enum InvalidationCause {
        /// An explicit node mutation or manual invalidation.
        Mutation,
        /// A node was added, removed, reordered, or reparented.
        Topology,
        /// An authored property changed.
        Property,
        /// Input or controller state changed.
        Interaction,
        /// A visual transform changed.
        Transform,
        /// The node's semantic state changed.
        Semantics,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    #[non_exhaustive]
    /// Counters and fingerprints from a frame observed by the caller.
    pub struct CoreFrameStats {
        /// Retained node count when the frame was reported.
        pub live_nodes: usize,
        /// Nodes inserted since the last reported frame.
        pub spawned: usize,
        /// Nodes removed since the last reported frame.
        pub removed: usize,
        /// Invalidation events counted for this frame.
        pub invalidations: usize,
        /// Layout passes executed for this frame.
        pub layout_passes: usize,
        /// Refreshes of retained affine geometry.
        pub affine_refreshes: usize,
        /// Input dispatches observed since the last report.
        pub input_events: usize,
        /// Node visits during hit testing.
        pub hit_visits: usize,
        /// Node visits to prune or reject strict tap candidates.
        pub strict_tap_prune_visits: usize,
        /// Commands present in the reported draw list.
        pub draw_commands: usize,
        /// Glyph instances present in the reported draw list.
        pub glyphs: usize,
        /// Hash of the public semantic snapshot when requested, otherwise zero.
        pub semantics_fingerprint: u64,
        /// Hash of the reported draw stream, or zero if paint is kept private.
        pub draw_list_fingerprint: u64,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Exposure policy for a semantic snapshot.
    pub enum SnapshotMode {
        /// Excludes debug overlays and agent-hidden nodes.
        #[default]
        Public,
        /// Includes exposed inspector-only nodes while retaining value redaction.
        Inspector,
    }
    #[derive(Clone, PartialEq)]
    /// Node and its effective semantics copied into a snapshot.
    pub struct SnapshotNode {
        /// Retained node ID in the source tree.
        pub id: NodeId,
        /// Parent in snapshot traversal, if present.
        pub parent: Option<NodeId>,
        /// Optional retained lookup key.
        pub key: Option<SmolStr>,
        /// Resolved visual bounds in logical pixels.
        pub bounds: Rect,
        /// Effective state used by runtime selectors.
        pub state: PseudoState,
        /// Projected semantics subject to the snapshot's exposure and privacy rules.
        pub semantics: SemanticsNode,
    }
    #[derive(Clone, Default, PartialEq)]
    /// Detached semantic and visual observation of the retained tree.
    pub struct UiSnapshot {
        /// Exposed nodes in the tree's snapshot traversal order.
        pub nodes: Vec<SnapshotNode>,
        /// Primary focus when the focused node is included in the snapshot.
        pub focused: Option<NodeId>,
    }
}

impl CoreFrameStats {
    /// Edits counters in a value before handing it to an observer or comparing frames.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }
}

/// Observer of retained invalidation, occupant retirement and completed frames.
pub trait UiObserver: Send + Sync {
    /// Receives the completed frame's counts and fingerprints at the reporting boundary.
    fn on_frame(&self, stats: CoreFrameStats);

    /// Receives an invalidation at a settled stage or frame boundary.
    /// The callback may reenter observation.
    fn on_invalidation(&self, _node: NodeId, _flags: DirtyFlags, _cause: InvalidationCause) {}

    /// Receives an invalidation stamped with the occupant at the time of the mutation.
    fn on_occupant_invalidation(
        &self,
        owner: OccupantId,
        flags: DirtyFlags,
        cause: InvalidationCause,
    ) {
        self.on_invalidation(owner.node, flags, cause);
    }

    /// Revokes an occupant's observation history at the next settled boundary.
    fn on_occupant_retired(&self, _owner: OccupantId) {}

    /// Opts in to computing a public semantic snapshot for each reported frame.
    /// Otherwise `CoreFrameStats::semantics_fingerprint` is zero.
    fn wants_semantics_fingerprint(&self) -> bool {
        false
    }
}

#[derive(Debug)]
enum ObservationRecord {
    Invalidated(OccupantId, DirtyFlags, InvalidationCause),
    Retired(OccupantId),
}

#[derive(Default)]
pub(crate) struct Observation {
    observer: Option<Arc<dyn UiObserver>>,
    pending: BoundaryBuffer<ObservationRecord, CoreFrameStats>,
    private_paint: bool,
}

impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Observation")
            .field("pending", &self.pending)
            .field("private_paint", &self.private_paint)
            .finish_non_exhaustive()
    }
}

struct ObserverDeferral<'a>(&'a mut UiTree);

impl Drop for ObserverDeferral<'_> {
    fn drop(&mut self) {
        self.0.observer_deferrals -= 1;
    }
}

impl UiSnapshot {
    /// Hashes the exposed nodes in traversal order and includes the projected focus.
    pub fn fingerprint(&self) -> u64 {
        let mut hash = FxHasher::default();
        self.focused.hash(&mut hash);
        for node in &self.nodes {
            let bounds = node.bounds;
            let bits = [bounds.x, bounds.y, bounds.width, bounds.height].map(f32::to_bits);
            (node.id, node.parent, &node.key, node.state, bits).hash(&mut hash);
            node.semantics.hash(&mut hash);
        }
        hash.finish()
    }
}

impl UiTree {
    accessors! {
        pub(crate) fn layer_roots(&self) -> impl DoubleEndedIterator<Item = NodeId> + '_ =
            self.layers().paint_order().map(|layer| layer.root);
        pub(crate) fn inline_children(&self, id: NodeId) -> impl DoubleEndedIterator<Item = NodeId> + '_ =
            self.children(id).iter().copied().filter(|&child| !self.layers().is_layer_root(child));
        pub(crate) fn track_observation(&mut self, update: impl FnOnce(&mut CoreFrameStats)) -> () = {
            if let Some(observation) = self.observation.as_mut().filter(|observation| observation.observer.is_some()) {
                update(&mut observation.pending.get_mut().summary);
            }
        };
        /// Replacing or disabling the observer discards pending events and counters.
        pub fn set_observer(&mut self, observer: Option<Arc<dyn UiObserver>>) -> () = {
            let private_paint = self.observation.as_ref().is_some_and(|observation| observation.private_paint);
            self.observation = (observer.is_some() || private_paint).then(|| Observation {
                observer, private_paint, ..Observation::default()
            });
        };
        /// Borrows the observer currently installed on this tree.
        pub fn observer(&self) -> Option<&Arc<dyn UiObserver>> =
            self.observation.as_ref().and_then(|observation| observation.observer.as_ref());
    }

    /// Copies resolved visual and semantic state using the requested exposure policy.
    pub fn snapshot(&self, mode: SnapshotMode) -> UiSnapshot {
        use SemanticsFlags as F;
        let roots = self
            .layout
            .root_ids()
            .filter(|&id| !self.layers().is_layer_root(id));
        let mut stack: Vec<_> = self
            .layer_roots()
            .rev()
            .chain(roots)
            .map(|id| (id, None))
            .collect();
        let mut snapshot = UiSnapshot::default();
        let mut hidden = F::HIDDEN;
        if mode == SnapshotMode::Public {
            hidden |= F::DEBUG_OVERLAY | F::AGENT_HIDDEN;
        }
        while let Some((id, parent)) = stack.pop() {
            let Some(semantics) = self.semantic_node(id) else {
                continue;
            };
            if semantics.flags.intersects(hidden) {
                continue;
            }
            snapshot.focused = snapshot
                .focused
                .or(self.focused().filter(|&focus| id == focus));
            let key = self
                .key(id)
                .filter(|_| !semantics.flags.contains(F::SECRET))
                .map(SmolStr::new);
            snapshot.nodes.push(SnapshotNode {
                id,
                parent,
                semantics,
                key,
                bounds: self.visual_bounds(id).unwrap_or_default(),
                state: self.pseudo_state(id),
            });
            stack.extend(
                self.inline_children(id)
                    .rev()
                    .map(|child| (child, Some(id))),
            );
        }
        if snapshot.nodes.iter().any(|node| {
            let sem = &node.semantics;
            sem.labelled_by_targets().next().is_some()
                || sem.described_by_targets().next().is_some()
                || sem
                    .properties
                    .as_ref()
                    .is_some_and(|props| props.error_message.is_some())
                || sem.active_descendant.is_some()
                || !sem.controls.is_empty()
                || !sem.owns.is_empty()
        }) {
            let exposed: FxHashSet<_> = snapshot
                .nodes
                .iter()
                .filter(|node| !node.semantics.flags.contains(F::SECRET))
                .map(|node| node.id)
                .collect();
            for node in &mut snapshot.nodes {
                let valid = |target: &NodeId| *target != node.id && exposed.contains(target);
                let sem = &mut node.semantics;
                sem.retain_relation_targets(|target| valid(&target));
                if sem
                    .properties
                    .as_ref()
                    .and_then(|props| props.error_message)
                    .is_some_and(|target| !valid(&target))
                {
                    let properties = sem.properties_mut();
                    properties.error_message = None;
                    if *properties == SemanticsProperties::default() {
                        sem.properties = None;
                    }
                }
                sem.active_descendant = sem.active_descendant.filter(valid);
                sem.controls.retain(valid);
                sem.owns.retain(valid);
            }
        }
        snapshot
    }

    pub(crate) fn observe_invalidation(
        &mut self,
        id: NodeId,
        flags: DirtyFlags,
        cause: InvalidationCause,
    ) {
        if cause == InvalidationCause::Semantics
            && !self
                .observation
                .as_ref()
                .is_some_and(|observation| observation.private_paint)
            && self
                .authored_semantics(id)
                .is_some_and(|semantics| semantics.flags.contains(SemanticsFlags::SECRET))
        {
            self.observation
                .get_or_insert_with(Default::default)
                .private_paint = true;
        }
        if self.observer().is_some()
            && let Some(owner) = self.occupant_id(id)
            && let Some(observation) = &mut self.observation
        {
            let pending = observation.pending.get_mut();
            pending.summary.invalidations += 1;
            pending
                .records
                .push(ObservationRecord::Invalidated(owner, flags, cause));
        }
    }

    pub(crate) fn observe_occupant_retired(&mut self, owner: OccupantId) {
        if let Some(observation) = self
            .observation
            .as_mut()
            .filter(|observation| observation.observer.is_some())
        {
            observation
                .pending
                .get_mut()
                .records
                .push(ObservationRecord::Retired(owner));
        }
    }

    pub(crate) fn observe_hit_visits(&self, visits: usize) {
        if let Some(observation) = self
            .observation
            .as_ref()
            .filter(|observation| observation.observer.is_some())
        {
            observation.pending.lock().summary.hit_visits += visits;
        }
    }

    /// Delivers pending invalidations without resetting frame counters.
    /// Call only after mutations are settled. A callback panic does not replay the batch.
    pub fn flush_observer_invalidations(&self) {
        if self.observer_deferrals == 0
            && let Some(observation) = &self.observation
            && let Some(observer) = &observation.observer
        {
            let (batch, ()) = observation.pending.seal(|_| ());
            deliver_invalidations(observer.as_ref(), &batch.records);
        }
    }

    /// Keeps nested publication boundaries from delivering an incomplete observation.
    /// The caller may flush invalidations once the outer operation has settled.
    #[doc(hidden)]
    pub fn defer_observer_invalidations<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        self.observer_deferrals += 1;
        let scope = ObserverDeferral(self);
        run(scope.0)
    }

    /// Reports settled frame counters and, if requested, a public semantic fingerprint.
    /// Extraction calls this automatically. Supply this tree's reused list for a cached frame.
    /// If the tree has held secret content, the draw count, glyph count and draw fingerprint
    /// are zero. An unlabelled draw list can contain cached private paint even after the
    /// secret node or its privacy flag is removed.
    pub fn observe_frame(&self, list: &DrawList) {
        if self.observer_deferrals == 0
            && let Some(observation) = &self.observation
            && let Some(observer) = &observation.observer
        {
            let (batch, mut stats) = observation.pending.seal(std::mem::take);
            deliver_invalidations(observer.as_ref(), &batch.records);
            stats.live_nodes = self.len();
            if !observation.private_paint {
                stats.draw_commands = list.commands().len();
                stats.glyphs = list.glyphs().len();
                stats.draw_list_fingerprint = list.fingerprint();
            }
            if observer.wants_semantics_fingerprint() {
                stats.semantics_fingerprint = self.snapshot(SnapshotMode::Public).fingerprint();
            }
            observer.on_frame(stats);
        }
    }
}

fn deliver_invalidations(observer: &dyn UiObserver, records: &[ObservationRecord]) {
    for record in records {
        match *record {
            ObservationRecord::Invalidated(owner, flags, cause) => {
                observer.on_occupant_invalidation(owner, flags, cause)
            }
            ObservationRecord::Retired(owner) => observer.on_occupant_retired(owner),
        }
    }
}
