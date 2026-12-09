use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap;

use super::{DataStore, WriteSource};
use crate::value::{PathId, PathOrigin, UiValue};

/// A producer handle for a store's canonical host sources.
///
/// Submit IDs issued by the store that created this handle. The last submission
/// for each path wins. The store validates the selected writes when it applies them.
#[derive(Clone)]
pub struct StoreIngressQueue(Arc<Mutex<FxHashMap<PathId, UiValue>>>);

impl std::fmt::Debug for StoreIngressQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreIngressQueue").finish_non_exhaustive()
    }
}

impl StoreIngressQueue {
    /// Queues an owned value for application when the store drains the ingress queue.
    pub fn submit(&self, path: PathId, value: UiValue) {
        self.pending().insert(path, value);
    }

    /// Reports whether the queue currently has pending writes.
    pub fn is_empty(&self) -> bool {
        self.pending().is_empty()
    }

    fn pending(&self) -> MutexGuard<'_, FxHashMap<PathId, UiValue>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Ingress {
    queue: StoreIngressQueue,
    staged: Vec<(PathId, UiValue)>,
}

impl Ingress {
    fn new() -> Self {
        Self {
            queue: StoreIngressQueue(Arc::default()),
            staged: Vec::new(),
        }
    }

    pub(super) fn finish(&mut self, committed: bool) {
        if committed {
            self.staged.clear();
        } else if !self.staged.is_empty() {
            let mut pending = self.queue.pending();
            for (path, value) in self.staged.drain(..) {
                pending.entry(path).or_insert(value);
            }
        }
    }
}

impl DataStore {
    /// Enables one ingress queue for this store and returns a producer handle.
    pub fn enable_ingress(&mut self) -> StoreIngressQueue {
        self.ingress.get_or_insert_with(Ingress::new).queue.clone()
    }

    /// Whether a producer has submitted writes for the next drain.
    pub fn has_pending_ingress(&self) -> bool {
        self.ingress
            .as_ref()
            .is_some_and(|ingress| !ingress.queue.is_empty())
    }

    /// Applies pending writes outside publication in ascending path order.
    /// Returns the number of changed sources. Computed paths settle on the next flush.
    pub fn drain_ingress(&mut self) -> usize {
        if self.batch.is_some() || self.journal.is_some() {
            return 0;
        }
        self.reap_dropped_mounts();
        let changed = self.apply_ingress();
        if let Some(ingress) = &mut self.ingress {
            ingress.finish(true);
        }
        changed
    }

    /// Applies one ingress batch inside the enclosing Phase A checkpoint.
    pub(crate) fn stage_ingress(&mut self) -> usize {
        debug_assert!(self.journal.is_some());
        debug_assert!(self.batch.is_some());
        self.apply_ingress()
    }

    fn apply_ingress(&mut self) -> usize {
        let Some(ingress) = &mut self.ingress else {
            return 0;
        };
        if !ingress.staged.is_empty() {
            return 0;
        }
        ingress.staged.extend(ingress.queue.pending().drain());
        ingress.staged.sort_unstable_by_key(|&(path, _)| path);
        let count = ingress.staged.len();
        let mut changed = 0;
        for index in 0..count {
            let (path, value) =
                self.ingress.as_ref().expect("enabled ingress").staged[index].clone();
            if self.origin(path) == Some(PathOrigin::Host)
                && self.state.projection_parent(path).is_none()
                && self.set_from(path, value, Some((WriteSource::Ingress, None)))
            {
                changed += 1;
            }
        }
        changed
    }
}
