use rustc_hash::FxHashMap;
use slotmap::KeyData;
use smallvec::smallvec;

use crate::{NodeId, UiTree};

// Live slotmap generations are odd. Rotated IDs occupy the even-generation space,
// excluding the AccessKit envelope IDs 0 and 1. The top bit remains synthetic.
const GENERATION_BIT: u64 = 1 << 32;
const LOW_BITS: u64 = GENERATION_BIT - 1;

#[derive(Debug, Default)]
pub(super) struct ReboundIds {
    by_node: FxHashMap<NodeId, u64>,
    by_id: FxHashMap<u64, NodeId>,
    next: u64,
}

impl ReboundIds {
    fn rotate(&mut self, node: NodeId) {
        // The counter starts at 2 and never reissues a revoked ID within this tree.
        let serial = self.next + 2;
        assert!(serial <= u64::MAX >> 2, "semantic ID space exhausted");
        self.next += 1;
        let id = (serial & LOW_BITS) | ((serial & !LOW_BITS) << 1);
        self.remove(node);
        self.by_node.insert(node, id);
        self.by_id.insert(id, node);
    }

    pub(super) fn remove(&mut self, node: NodeId) {
        if let Some(id) = self.by_node.remove(&node) {
            self.by_id.remove(&id);
        }
    }
}

impl UiTree {
    /// The current external semantic ID of a retained node.
    pub fn semantics_id(&self, node: NodeId) -> u64 {
        self.a11y_changes
            .rebound_ids
            .by_node
            .get(&node)
            .copied()
            .unwrap_or_else(|| node.semantics_id())
    }

    pub fn node_for_semantics_id(&self, raw: u64) -> Option<NodeId> {
        if raw >> 63 != 0 {
            return None;
        }
        if raw & GENERATION_BIT == 0 {
            return self.a11y_changes.rebound_ids.by_id.get(&raw).copied();
        }
        // Recover either slotmap generation that shares these low 63 bits.
        [raw, raw | (1 << 63)]
            .into_iter()
            .map(|id| NodeId::from(KeyData::from_ffi(id)))
            .find(|&id| self.kind(id).is_some() && self.semantics_id(id) == raw)
    }

    /// Revokes the external IDs of a recycled subtree before rebinding it to a different
    /// domain item. Retained node IDs and content remain available to the rebinder.
    pub fn rotate_semantic_ids(&mut self, root: NodeId) {
        if self.kind(root).is_none() {
            return;
        }
        let mut pending: smallvec::SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(node) = pending.pop() {
            self.a11y_changes.rebound_ids.rotate(node);
            self.a11y_changes.announcements.clear(node);
            self.invalidate_drop_destination(node);
            self.mark_semantics(node);
            self.invalidate_recycled_drag_preview(node);
            pending.extend_from_slice(self.children(node));
        }
        if let Some(parent) = self.route_parent(root) {
            self.mark_semantics(parent);
        }
        self.retire_detached_layers(Some(root));
    }
}
