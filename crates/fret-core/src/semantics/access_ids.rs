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
        self.retire_occupants(root, false);
    }

    /// Retires the occupants of a retained subtree and rotates their external semantic IDs.
    /// Returns the root's new epoch when the root is live.
    pub fn retire_occupant(&mut self, root: NodeId) -> Option<OccupantEpoch> {
        self.retire_occupants(root, true)
    }

    fn retire_occupants(
        &mut self,
        root: NodeId,
        close_presentations: bool,
    ) -> Option<OccupantEpoch> {
        self.kind(root)?;
        // Resolve the presentation and focus return routes while their scope records are live.
        if close_presentations {
            self.close_layers_in(root, None);
            self.retire_detached_layers(Some(root));
        }
        self.invalidate_command_scope(root);
        self.cancel_key_chord_in_route(root);
        self.break_click_sequence_in(root);
        let mut retired = self.has_input_output().then(rustc_hash::FxHashSet::default);
        let root_epoch = self.retire_node_occupant(root);
        if let Some(retired) = &mut retired {
            retired.insert(root);
        }
        let mut pending = SmallVec::<[NodeId; 16]>::from_slice(self.children(root));
        while let Some(node) = pending.pop() {
            self.retire_node_occupant(node);
            if let Some(retired) = &mut retired {
                retired.insert(node);
            }
            pending.extend_from_slice(self.children(node));
        }
        if let Some(parent) = self.route_parent(root) {
            self.mark_semantics(parent);
        }
        if let Some(retired) = retired {
            self.retire_recycled_output(&retired);
        }
        if !close_presentations {
            // The semantic-ID shim preserves presentations that opt out of detachment.
            self.retire_detached_layers(Some(root));
        }
        Some(root_epoch)
    }

    fn retire_node_occupant(&mut self, node: NodeId) -> OccupantEpoch {
        let old_epoch = self.occupants.epoch(node);
        let old_occupant = OccupantId {
            tree: self.id(),
            node,
            epoch: old_epoch,
        };
        let new_epoch = self.occupants.advance(node);
        self.cancel_gestures_for_occupant(old_occupant);
        self.cancel_target_input(node, false);
        self.cancel_path_edits(node);
        self.retire_text_occupant(node);
        self.retire_flip_occupant(node);
        self.scope_tree.retire_node(node);
        if self.focused_seats().any(|(_, target)| target == node) {
            // Live focus follows the slot. History entries carry the retired epoch and
            // fail lookup. Batch recycling separately recovers focus before rebinding.
            self.clear_logical_focus_item(node);
            self.clear_logical_focus_cursors(node);
            self.take_logical_focus_restores(|owner| owner == node);
        } else {
            self.focus.retire_occupant(node);
        }
        self.retire_active_descendant(node);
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
