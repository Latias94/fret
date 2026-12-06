use slotmap::KeyData;
use smallvec::SmallVec;

use crate::{
    FrameDiagnosticRecord, NodeId, OccupantEpoch, OccupantId, UiTree,
    state::SEMANTICS_GENERATION_BIT,
};

// The accessibility cursor still delegates cleanup here. UiTree owns the rebound records.
#[derive(Debug, Default)]
pub(super) struct ReboundIds;

impl ReboundIds {
    pub(super) fn remove(&mut self, _node: NodeId) {}
}

impl UiTree {
    /// Returns the current occupant epoch of a live node, including its implicit initial epoch.
    pub fn occupant_epoch(&self, node: NodeId) -> Option<OccupantEpoch> {
        self.kind(node)?;
        Some(self.occupants.epoch(node))
    }

    /// Issues a credential for the current occupant in this tree.
    pub fn occupant_id(&self, node: NodeId) -> Option<OccupantId> {
        Some(OccupantId {
            tree: self.id(),
            node,
            epoch: self.occupant_epoch(node)?,
        })
    }

    /// The current external semantic ID of a retained node.
    pub fn semantics_id(&self, node: NodeId) -> u64 {
        self.occupants.semantics_id(node)
    }

    pub fn node_for_semantics_id(&self, raw: u64) -> Option<NodeId> {
        if raw >> 63 != 0 {
            return None;
        }
        if raw & SEMANTICS_GENERATION_BIT == 0 {
            return self.occupants.node_for_semantics_id(raw);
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
        let _ = self.retire_occupant(root);
    }

    /// Retires the occupants of a retained subtree and rotates their external semantic IDs.
    /// Returns the root's new epoch when the root is live.
    pub fn retire_occupant(&mut self, root: NodeId) -> Option<OccupantEpoch> {
        self.kind(root)?;
        let root_epoch = self.retire_node_occupant(root);
        let mut pending = SmallVec::<[NodeId; 16]>::from_slice(self.children(root));
        while let Some(node) = pending.pop() {
            self.retire_node_occupant(node);
            pending.extend_from_slice(self.children(node));
        }
        if let Some(parent) = self.route_parent(root) {
            self.mark_semantics(parent);
        }
        self.retire_detached_layers(Some(root));
        Some(root_epoch)
    }

    fn retire_node_occupant(&mut self, node: NodeId) -> OccupantEpoch {
        let old_epoch = self.occupants.epoch(node);
        let new_epoch = self.occupants.advance(node);
        self.a11y_changes.announcements.clear(node);
        self.invalidate_drop_destination(node);
        self.mark_semantics(node);
        self.invalidate_recycled_drag_preview(node);
        self.record_diagnostic(FrameDiagnosticRecord::OccupantRetired {
            node,
            old_epoch,
            new_epoch,
        });
        new_epoch
    }
}
