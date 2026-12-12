use slotmap::KeyData;
use smallvec::SmallVec;

use crate::{
    FrameDiagnosticRecord, NodeId, OccupantEpoch, OccupantId, UiTree,
    state::SEMANTICS_GENERATION_BIT,
};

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

    /// Resolves a current semantic identity to its retained node, if still available.
    pub fn node_for_semantics_id(&self, raw: u64) -> Option<NodeId> {
        if raw >> 63 != 0 {
            return None;
        }
        if raw & SEMANTICS_GENERATION_BIT == 0 {
            return self
                .occupants
                .node_for_semantics_id(raw)
                .filter(|&id| !self.is_exiting_snapshot(id));
        }
        // Recover either slotmap generation that shares these low 63 bits.
        [raw, raw | (1 << 63)]
            .into_iter()
            .map(|id| NodeId::from(KeyData::from_ffi(id)))
            .find(|&id| {
                self.kind(id).is_some()
                    && self.semantics_id(id) == raw
                    && !self.is_exiting_snapshot(id)
            })
    }

    /// Revokes a retained subtree's external semantic IDs without replacing its occupants.
    /// To rebind the subtree to a different domain item, use [`Self::retire_occupant`].
    pub fn rotate_semantic_ids(&mut self, root: NodeId) {
        if self.kind(root).is_none() {
            return;
        }
        let mut pending = SmallVec::<[NodeId; 16]>::new();
        pending.push(root);
        while let Some(node) = pending.pop() {
            self.occupants.rotate_semantic_id(node);
            self.publish_semantic_identity(node);
            pending.extend_from_slice(self.children(node));
        }
        self.publish_semantic_parent(root);
    }

    /// Retires the occupants of a retained subtree and rotates their external semantic IDs.
    /// Returns the root's new epoch when the root is live.
    pub fn retire_occupant(&mut self, root: NodeId) -> Option<OccupantEpoch> {
        self.kind(root)?;
        self.close_layers_in(root);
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
        self.publish_semantic_parent(root);
        if let Some(retired) = retired {
            self.retire_recycled_output(&retired);
        }
        Some(root_epoch)
    }

    fn publish_semantic_parent(&mut self, root: NodeId) {
        if let Some(parent) = self.route_parent(root) {
            self.mark_semantics(parent);
        }
    }

    fn publish_semantic_identity(&mut self, node: NodeId) {
        self.a11y_changes.announcements.clear(node);
        self.mark_semantics(node);
    }

    fn retire_node_occupant(&mut self, node: NodeId) -> OccupantEpoch {
        if self.has_explicit_exit_snapshot(node) {
            self.cancel_exit(node);
        }
        let old_epoch = self.occupants.epoch(node);
        let old_occupant = OccupantId {
            tree: self.id(),
            node,
            epoch: old_epoch,
        };
        let new_epoch = self.occupants.advance(node);
        self.forget_declarative_portal(node);
        if self.parked_panels.remove(node).is_some() {
            self.invalidate_paint_order();
            self.mark_subtree_paint(node);
        }
        self.observe_occupant_retired(old_occupant);
        self.wake_registry.retire_owner(node);
        self.cancel_gestures_for_occupant(old_occupant);
        self.cancel_target_input(node, false);
        self.cancel_path_edits(node);
        self.retire_text_occupant(node);
        let new_occupant = OccupantId {
            epoch: new_epoch,
            ..old_occupant
        };
        self.retire_motion_occupant(new_occupant);
        self.retire_sprite_atlas(new_occupant);
        self.retire_flip_occupant(node);
        self.set_paint_transform(node, None);
        self.clear_reveal_start_extents(node);
        self.retire_anim_frame_request(node);
        self.scope_tree.retire_node(node);
        self.retire_focus_scope(node);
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
        // Refresh occupant-bound selector overrides even when the input state stayed the same.
        self.pseudo_dirty.insert(node);
        self.publish_semantic_identity(node);
        self.invalidate_drop_destination(node);
        self.invalidate_recycled_drag_preview(node);
        self.record_diagnostic(FrameDiagnosticRecord::OccupantRetired {
            node,
            old_epoch,
            new_epoch,
        });
        new_epoch
    }
}
