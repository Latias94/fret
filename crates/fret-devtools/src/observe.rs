use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use fret_core::{
    DirtyFlags, NodeId, TreeId, UiTree,
    observe::{CoreFrameStats, InvalidationCause, UiObserver},
};

const INVALIDATION_LIMIT: usize = 512;
static INSPECTED_TREES: Mutex<BTreeSet<TreeId>> = Mutex::new(BTreeSet::new());

/// The latest structural work counts. Fingerprints are left with the host observer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameCounters {
    pub live_nodes: usize,
    pub spawned: usize,
    pub removed: usize,
    pub invalidations: usize,
    pub layout_passes: usize,
    pub affine_refreshes: usize,
    pub input_events: usize,
    pub draw_commands: usize,
    pub glyphs: usize,
}

impl From<CoreFrameStats> for FrameCounters {
    fn from(stats: CoreFrameStats) -> Self {
        Self {
            live_nodes: stats.live_nodes,
            spawned: stats.spawned,
            removed: stats.removed,
            invalidations: stats.invalidations,
            layout_passes: stats.layout_passes,
            affine_refreshes: stats.affine_refreshes,
            input_events: stats.input_events,
            draw_commands: stats.draw_commands,
            glyphs: stats.glyphs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalidation {
    pub node: NodeId,
    pub flags: DirtyFlags,
    pub cause: InvalidationCause,
}

#[derive(Default)]
pub(crate) struct Observed {
    pub paused: bool,
    pub frames: u64,
    pub counters: Option<FrameCounters>,
    pub hierarchy_revision: u64,
    pub hierarchy_candidates: BTreeSet<NodeId>,
    pub recent_invalidations: VecDeque<Invalidation>,
}

/// Reserve one wrapper per tree so teardown always restores the exact previous observer.
pub(crate) struct ObserverSlot(TreeId);

impl ObserverSlot {
    pub fn reserve(tree: TreeId) -> Option<Self> {
        let inserted = INSPECTED_TREES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tree);
        inserted.then(|| Self(tree))
    }
}

impl Drop for ObserverSlot {
    fn drop(&mut self) {
        INSPECTED_TREES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

pub(crate) struct Observer {
    previous: Option<Arc<dyn UiObserver>>,
    observed: Weak<Mutex<Observed>>,
}

impl Observer {
    pub fn install(tree: &mut UiTree, observed: &Arc<Mutex<Observed>>) -> Arc<Self> {
        let observer = Arc::new(Self {
            previous: tree.observer().cloned(),
            observed: Arc::downgrade(observed),
        });
        tree.set_observer(Some(observer.clone()));
        observer
    }

    pub fn restore(self: &Arc<Self>, tree: &mut UiTree) {
        let installed: Arc<dyn UiObserver> = self.clone();
        if tree
            .observer()
            .is_some_and(|observer| Arc::ptr_eq(observer, &installed))
        {
            tree.set_observer(self.previous.clone());
        }
    }
}

impl UiObserver for Observer {
    fn on_frame(&self, stats: CoreFrameStats) {
        if let Some(observed) = self.observed.upgrade()
            && let mut observed = observed.lock().unwrap_or_else(PoisonError::into_inner)
            && !observed.paused
        {
            observed.frames = observed.frames.saturating_add(1);
            observed.counters = Some(stats.into());
        }
        if let Some(previous) = &self.previous {
            previous.on_frame(stats);
        }
    }

    fn on_invalidation(&self, node: NodeId, flags: DirtyFlags, cause: InvalidationCause) {
        if let Some(observed) = self.observed.upgrade()
            && let mut observed = observed.lock().unwrap_or_else(PoisonError::into_inner)
            && !observed.paused
        {
            if matches!(
                cause,
                InvalidationCause::Topology | InvalidationCause::Semantics
            ) {
                observed.hierarchy_candidates.insert(node);
            }
            if observed.recent_invalidations.len() == INVALIDATION_LIMIT {
                observed.recent_invalidations.pop_front();
            }
            observed
                .recent_invalidations
                .push_back(Invalidation { node, flags, cause });
        }
        if let Some(previous) = &self.previous {
            previous.on_invalidation(node, flags, cause);
        }
    }

    fn wants_semantics_fingerprint(&self) -> bool {
        self.previous
            .as_ref()
            .is_some_and(|observer| observer.wants_semantics_fingerprint())
    }
}
