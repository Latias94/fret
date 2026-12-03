//! Incremental removal delivery for owners that keep per-node state outside the tree.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use smallvec::SmallVec;

use crate::{NodeId, TreeId, UiTree};

type CursorPositions = Mutex<SmallVec<[Weak<AtomicU64>; 1]>>;
const MAX_REMOVALS: usize = 4096;

/// Removal history expired. Reconcile the subscriber's tracked nodes against the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovalLagged;

/// Records which removals a subscriber has read from one tree.
#[derive(Debug)]
pub struct RemovalCursor {
    tree: TreeId,
    next: Arc<AtomicU64>,
    source: Weak<CursorPositions>,
}

impl RemovalCursor {
    /// Reports whether the tree that issued this cursor is still alive.
    pub fn is_live(&self) -> bool {
        self.source.strong_count() != 0
    }
}

#[derive(Debug, Default)]
pub(crate) struct Removals {
    start: u64,
    nodes: VecDeque<NodeId>,
    readers: Arc<CursorPositions>,
}

impl Removals {
    fn subscribe(&self, tree: TreeId) -> RemovalCursor {
        let next = Arc::new(AtomicU64::new(self.start + self.nodes.len() as u64));
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        if readers.len() == readers.capacity() {
            // Reclaim abandoned positions even when the tree never removes a node.
            readers.retain(|reader| reader.strong_count() != 0);
            if readers.len() <= readers.capacity() / 4 {
                readers.shrink_to_fit();
            }
            // Leave headroom after collecting only a few positions so churn near
            // capacity does not repeatedly scan the live registry.
            let headroom = readers.len() / 2 + 1;
            readers.reserve(headroom);
        }
        readers.push(Arc::downgrade(&next));
        RemovalCursor {
            tree,
            next,
            source: Arc::downgrade(&self.readers),
        }
    }

    // Compaction runs once per removed subtree. The ring caps unread history.
    pub(crate) fn begin(&mut self) -> bool {
        if Arc::weak_count(&self.readers) == 0 && self.nodes.is_empty() {
            return false;
        }
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        let mut floor = self.start + self.nodes.len() as u64;
        readers.retain(|reader| {
            let Some(next) = reader.upgrade() else {
                return false;
            };
            floor = floor.min(next.load(Ordering::Relaxed).max(self.start));
            true
        });
        self.nodes.drain(..(floor - self.start) as usize);
        self.start = floor;
        !readers.is_empty()
    }

    pub(crate) fn push(&mut self, node: NodeId) {
        if self.nodes.len() == MAX_REMOVALS {
            self.nodes.pop_front();
            self.start += 1;
        }
        self.nodes.push_back(node);
    }
}

impl UiTree {
    /// Records removals that occur after this call. Each cursor advances independently.
    pub fn removal_cursor(&self) -> RemovalCursor {
        self.removals.subscribe(self.id())
    }

    /// Number of removal positions retained in the registry, including dropped cursors
    /// awaiting compaction. Reading this diagnostic does not sweep the registry.
    pub fn removal_subscriber_slots(&self) -> usize {
        self.removals
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Reads unseen removals without waiting. A cursor from another tree yields no items.
    /// If history expired, the cursor advances to the end and the caller must prune its own cache.
    pub fn drain_removals<'a>(
        &'a self,
        cursor: &'a mut RemovalCursor,
    ) -> Result<impl Iterator<Item = NodeId> + 'a, RemovalLagged> {
        let start = if cursor.tree == self.id() {
            let next = cursor.next.load(Ordering::Relaxed);
            let Some(offset) = next.checked_sub(self.removals.start) else {
                let end = self.removals.start + self.removals.nodes.len() as u64;
                cursor.next.store(end, Ordering::Relaxed);
                return Err(RemovalLagged);
            };
            offset as usize
        } else {
            self.removals.nodes.len()
        };
        Ok(self
            .removals
            .nodes
            .iter()
            .skip(start)
            .copied()
            .inspect(|_| {
                cursor.next.fetch_add(1, Ordering::Relaxed);
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_tree_reclaims_dropped_cursors_during_subscription_churn() {
        let tree = UiTree::new();
        let persistent = tree.removal_cursor();
        for _ in 0..800 {
            drop(tree.removal_cursor());
            assert!(tree.removal_subscriber_slots() <= 4);
            let readers = tree.removals.readers.lock().unwrap();
            assert_eq!(
                readers
                    .iter()
                    .filter(|reader| reader.strong_count() != 0)
                    .count(),
                1
            );
        }
        assert!(persistent.is_live());
    }

    #[test]
    fn a_nearly_full_live_registry_gets_headroom_after_sweeping() {
        let tree = UiTree::new();
        let mut cursors = Vec::new();
        loop {
            cursors.push(tree.removal_cursor());
            let readers = tree.removals.readers.lock().unwrap();
            if readers.len() >= 32 && readers.len() == readers.capacity() {
                break;
            }
        }
        drop(cursors.pop());
        cursors.push(tree.removal_cursor());
        let readers = tree.removals.readers.lock().unwrap();
        assert_eq!(readers.len(), cursors.len());
        assert!(readers.capacity() - readers.len() >= cursors.len() / 4);
    }
}
