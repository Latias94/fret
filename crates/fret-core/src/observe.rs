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
    pub enum InvalidationCause { Mutation, Topology, Property, Interaction, Transform, Semantics, }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    #[non_exhaustive]
    pub struct CoreFrameStats {
        pub live_nodes: usize, pub spawned: usize, pub removed: usize, pub invalidations: usize,
        pub layout_passes: usize, pub affine_refreshes: usize, pub input_events: usize,
        pub hit_visits: usize,
        pub strict_tap_prune_visits: usize,
        pub draw_commands: usize, pub glyphs: usize,
        pub semantics_fingerprint: u64, pub draw_list_fingerprint: u64,
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub enum SnapshotMode { #[default] Public, Inspector, }
    #[derive(Clone, PartialEq)]
    pub struct SnapshotNode {
        pub id: NodeId, pub parent: Option<NodeId>, pub key: Option<SmolStr>,
        pub bounds: Rect, pub state: PseudoState, pub semantics: SemanticsNode,
    }
    #[derive(Clone, Default, PartialEq)]
    pub struct UiSnapshot { pub nodes: Vec<SnapshotNode>, pub focused: Option<NodeId> }
}

impl CoreFrameStats {
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }
}

pub trait UiObserver: Send + Sync {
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
        pub fn observer(&self) -> Option<&Arc<dyn UiObserver>> =
            self.observation.as_ref().and_then(|observation| observation.observer.as_ref());
    }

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
