use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use fret_core::{
    DirtyFlags, NodeId, OccupantId, TreeId, UiTree,
    observe::{CoreFrameStats, InvalidationCause, UiObserver},
};

use crate::Preview;

const INVALIDATION_LIMIT: usize = 512;
static INSPECTED_TREES: Mutex<BTreeMap<TreeId, TreeObservers>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
struct TreeObservers {
    surfaces: BTreeSet<NodeId>,
    observer: Weak<Observer>,
}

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
    pub occupant: OccupantId,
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
    pub selected: Option<OccupantId>,
    pub preview: Option<Preview>,
    pub collapsed: HashSet<OccupantId>,
    pub recent_invalidations: VecDeque<Invalidation>,
}

pub(crate) struct ObserverSlot(TreeId, NodeId);

impl ObserverSlot {
    pub fn reserve(tree: TreeId, surface: NodeId) -> Option<Self> {
        let mut trees = INSPECTED_TREES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        trees.retain(|_, state| !state.surfaces.is_empty() || state.observer.strong_count() != 0);
        if !trees.entry(tree).or_default().surfaces.insert(surface) {
            return None;
        }
        Some(Self(tree, surface))
    }
}

impl Drop for ObserverSlot {
    fn drop(&mut self) {
        if let Some(state) = INSPECTED_TREES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.0)
        {
            state.surfaces.remove(&self.1);
        }
    }
}

pub(crate) struct Observer {
    previous: Option<Arc<dyn UiObserver>>,
    observed: Mutex<Vec<Weak<Mutex<Observed>>>>,
}

impl Observer {
    pub fn install(tree: &mut UiTree, observed: &Arc<Mutex<Observed>>) -> Arc<Self> {
        let mut trees = INSPECTED_TREES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let state = trees.entry(tree.id()).or_default();
        if let Some(observer) = state.observer.upgrade()
            && observer.is_installed(tree)
        {
            let mut samples = observer
                .observed
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            samples.retain(|sample| sample.strong_count() != 0);
            samples.push(Arc::downgrade(observed));
            drop(samples);
            return observer;
        }
        let observer = Arc::new(Self {
            previous: tree.observer().cloned(),
            observed: Mutex::new(vec![Arc::downgrade(observed)]),
        });
        state.observer = Arc::downgrade(&observer);
        tree.set_observer(Some(observer.clone()));
        observer
    }

    fn is_installed(self: &Arc<Self>, tree: &UiTree) -> bool {
        let installed: Arc<dyn UiObserver> = self.clone();
        tree.observer()
            .is_some_and(|observer| Arc::ptr_eq(observer, &installed))
    }

    pub fn restore(self: &Arc<Self>, tree: &mut UiTree) {
        let mut samples = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
        samples.retain(|sample| sample.strong_count() != 0);
        if samples.is_empty() && self.is_installed(tree) {
            tree.set_observer(self.previous.clone());
        }
    }

    fn for_each_sample(&self, mut update: impl FnMut(&mut Observed)) {
        let samples = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
        for sample in samples.iter().filter_map(Weak::upgrade) {
            update(&mut sample.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }
}

impl UiObserver for Observer {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.for_each_sample(|observed| {
            if !observed.paused {
                observed.frames = observed.frames.saturating_add(1);
                observed.counters = Some(stats.into());
            }
        });
        if let Some(previous) = &self.previous {
            previous.on_frame(stats);
        }
    }

    fn on_occupant_invalidation(
        &self,
        occupant: OccupantId,
        flags: DirtyFlags,
        cause: InvalidationCause,
    ) {
        self.for_each_sample(|observed| {
            if observed.paused {
                return;
            }
            if matches!(
                cause,
                InvalidationCause::Topology | InvalidationCause::Semantics
            ) {
                observed.hierarchy_candidates.insert(occupant.node);
            }
            if observed.recent_invalidations.len() == INVALIDATION_LIMIT {
                observed.recent_invalidations.pop_front();
            }
            observed.recent_invalidations.push_back(Invalidation {
                node: occupant.node,
                occupant,
                flags,
                cause,
            });
        });
        if let Some(previous) = &self.previous {
            previous.on_occupant_invalidation(occupant, flags, cause);
        }
    }

    fn on_occupant_retired(&self, occupant: OccupantId) {
        self.for_each_sample(|observed| {
            if observed.selected == Some(occupant) {
                observed.selected = None;
            }
            if observed
                .preview
                .is_some_and(|preview| preview.owner == occupant)
            {
                observed.preview = None;
            }
            observed.collapsed.remove(&occupant);
            observed
                .recent_invalidations
                .retain(|event| event.occupant != occupant);
            if !observed.paused {
                observed.hierarchy_candidates.insert(occupant.node);
            }
        });
        if let Some(previous) = &self.previous {
            previous.on_occupant_retired(occupant);
        }
    }

    fn wants_semantics_fingerprint(&self) -> bool {
        self.previous
            .as_ref()
            .is_some_and(|observer| observer.wants_semantics_fingerprint())
    }
}
