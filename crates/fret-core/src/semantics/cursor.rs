use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock, Weak},
};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{NodeId, TreeId, UiTree};

use super::{A11yChange, access_ids::ReboundIds, announcements::Announcements};

const HISTORY_LIMIT: usize = 4096;
type Change = (NodeId, A11yChange);

/// The unread history expired. Rebuild the projection from the current tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct A11yLagged;

/// An independent, opt-in reader of a tree's accessibility changes.
#[derive(Debug)]
pub struct A11yCursor {
    tree: TreeId,
    position: u64,
    _subscription: Weak<()>,
}

#[derive(Debug, Default)]
pub(crate) struct A11yChanges {
    subscribers: OnceLock<Arc<()>>,
    history: VecDeque<Change>,
    position: u64,
    pub(super) rebound_ids: ReboundIds,
    pub(super) active_descendants: FxHashMap<NodeId, smallvec::SmallVec<[NodeId; 1]>>,
    pub(super) description_anchors: FxHashMap<NodeId, NodeId>,
    pub(super) descriptions: FxHashMap<NodeId, SmallVec<[NodeId; 4]>>,
    pub(super) announcements: Announcements,
}

impl A11yChanges {
    pub(crate) fn remove_node(&mut self, node: NodeId) {
        self.rebound_ids.remove(node);
        self.announcements.remove(node);
        self.record(node, A11yChange::Removed);
    }

    fn subscribe(&self, tree: TreeId) -> A11yCursor {
        A11yCursor {
            tree,
            position: self.position,
            _subscription: Arc::downgrade(self.subscribers.get_or_init(|| Arc::new(()))),
        }
    }

    pub(crate) fn record(&mut self, node: NodeId, change: A11yChange) {
        if self
            .subscribers
            .get()
            .is_none_or(|token| Arc::weak_count(token) == 0)
        {
            if self.history.capacity() != 0 {
                self.history = VecDeque::new();
            }
            return;
        }
        if self.history.len() == HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.history.push_back((node, change));
        self.position = self.position.wrapping_add(1);
    }
}

impl A11yCursor {
    /// Tests for unseen changes without advancing this subscription.
    pub fn has_pending(&self, tree: &UiTree) -> bool {
        self.tree == tree.id() && self.position != tree.a11y_changes.position
    }

    /// Reads all unseen changes and advances this subscription.
    ///
    /// Each node is returned once in unspecified order. Removal takes precedence over a full
    /// update, which takes precedence over geometry. A foreign tree yields no changes. If history
    /// expired, returns [`A11yLagged`] and advances to the current snapshot.
    pub fn pull(
        &mut self,
        tree: &UiTree,
    ) -> Result<impl Iterator<Item = (NodeId, A11yChange)> + use<>, A11yLagged> {
        let mut changes = FxHashMap::default();
        if self.tree == tree.id() {
            let source = &tree.a11y_changes;
            let unread = source.position.wrapping_sub(self.position);
            self.position = source.position;
            if unread > source.history.len() as u64 {
                return Err(A11yLagged);
            }
            for &(node, change) in source
                .history
                .iter()
                .skip(source.history.len() - unread as usize)
            {
                changes
                    .entry(node)
                    .and_modify(|current| *current = merge(*current, change))
                    .or_insert(change);
            }
        }
        Ok(changes.into_iter())
    }
}

fn merge(previous: A11yChange, next: A11yChange) -> A11yChange {
    use A11yChange::{Full, Removed, Transform};
    match (previous, next) {
        (Removed, _) | (_, Removed) => Removed,
        (Full, _) | (_, Full) => Full,
        (Transform, Transform) => Transform,
    }
}

impl UiTree {
    /// Subscribes to changes after the current snapshot. Dropping the cursor unsubscribes it.
    pub fn subscribe_a11y(&self) -> A11yCursor {
        self.a11y_changes.subscribe(self.id())
    }
}
