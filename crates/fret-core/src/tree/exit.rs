use rustc_hash::FxHashSet;
use slotmap::SparseSecondaryMap;

use fret_render::{BlendMode, ClipBox, Rect};

use crate::runtime::{ExitSnapshotId, ExitingSnapshotQueue};
use crate::{NodeId, NodeKind, OccupantId, PseudoState, UiTree, spatial::TransformSpace};

type PortalPaintSpace = ((TransformSpace, Option<ClipBox>), Rect);

/// Presentation of a retained controller panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPresence {
    /// Participates in flow. A controller can interpolate its visible extent.
    InFlowReveal,
    /// Withdraws interaction and retains the outgoing paint for the authored exit.
    ExitPaint,
    /// Withdraws paint and interaction while optionally reserving its layout slot.
    Park {
        /// Keeps the outgoing panel's slot in flow during hover-reflow pause.
        reserve_layout: bool,
    },
}

/// The occupant and transition generation owning the retained exit paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelExit {
    owner: OccupantId,
    epoch: u64,
}

#[derive(Debug)]
struct FrozenLayer {
    bounds: Rect,
    portal_space: Option<PortalPaintSpace>,
}

#[derive(Debug, Default)]
pub(super) struct ExitSnapshots {
    queue: Option<ExitingSnapshotQueue<OccupantId>>,
    tickets: SparseSecondaryMap<NodeId, ExitSnapshotId>,
    roots: SparseSecondaryMap<NodeId, Option<Rect>>,
    layers: SparseSecondaryMap<NodeId, FrozenLayer>,
    walk: Vec<(NodeId, usize)>,
    revoked_routes: FxHashSet<NodeId>,
}

impl UiTree {
    pub(crate) const EXIT_ALPHA_FLOOR: f32 = 1.0 / 255.0;

    pub(crate) fn exit_alpha_factor(&self, node: NodeId) -> Option<f32> {
        let flags = self.styles.flags.get(node)?;
        (flags.blend_mode == BlendMode::SrcOver && self.color_matrix(node).is_none())
            .then(|| flags.opacity.clamp(0.0, 1.0))
    }

    pub(crate) fn exit_subtree_respects_alpha(
        &self,
        root: NodeId,
        pending: &mut Vec<NodeId>,
    ) -> bool {
        pending.push(root);
        while let Some(node) = pending.pop() {
            if !self.eligibility(node).is_painted() {
                continue;
            }
            if self.exit_alpha_factor(node).is_none()
                || matches!(
                    self.kind(node),
                    Some(NodeKind::RenderSlot { .. } | NodeKind::Custom { .. })
                )
            {
                pending.clear();
                return false;
            }
            pending.extend_from_slice(self.children(node));
        }
        true
    }

    /// Updates panel presence for its current occupant, returning the ticket for a retained exit.
    pub fn set_panel_presence(
        &mut self,
        owner: OccupantId,
        presence: PanelPresence,
    ) -> Option<PanelExit> {
        if !owner.is_live_in(self) {
            return None;
        }
        let id = owner.node;
        let in_flow = matches!(
            presence,
            PanelPresence::Park {
                reserve_layout: true
            }
        );
        let changed = if in_flow {
            self.parked_panels.insert(id, owner.epoch) != Some(owner.epoch)
        } else {
            self.parked_panels.remove(id).is_some()
        };
        self.set_control_hidden(
            id,
            matches!(
                presence,
                PanelPresence::Park {
                    reserve_layout: false
                }
            ),
        );
        if changed {
            if in_flow {
                self.on_lifecycle_transition(crate::lifecycle::Transition::NodeHidden(id));
            }
            self.style_changed(id, super::PAINT_A11Y | super::DirtyFlags::HIT, true, true);
        }
        if presence == PanelPresence::ExitPaint && self.start_exit(id) {
            return Some(PanelExit {
                owner,
                epoch: self.transition_epoch(id)?,
            });
        }
        None
    }

    /// Releases a finished exit for reuse. A stale ticket cannot affect the current occupant.
    pub fn settle_panel_exit(&mut self, ticket: PanelExit) -> bool {
        if ticket.owner.is_live_in(self)
            && self.transition_epoch(ticket.owner.node) == Some(ticket.epoch)
        {
            let id = ticket.owner.node;
            self.clear_completed_exit(id);
            self.transition_epoch(id) != Some(ticket.epoch)
        } else {
            true
        }
    }

    /// Revokes an outgoing panel's exit before revealing or releasing the slot.
    pub fn cancel_panel_exit(&mut self, ticket: PanelExit) {
        if ticket.owner.is_live_in(self)
            && self.transition_epoch(ticket.owner.node) == Some(ticket.epoch)
        {
            self.cancel_exit(ticket.owner.node);
        }
    }

    pub(crate) fn panel_parked_in_flow(&self, id: NodeId) -> bool {
        self.parked_panels
            .get(id)
            .is_some_and(|&epoch| self.occupant_epoch(id) == Some(epoch))
    }

    /// The clipped slot geometry of a panel parked with layout reserved.
    pub fn parked_panel_bounds(&self, owner: OccupantId) -> Option<Rect> {
        (owner.is_live_in(self) && self.panel_parked_in_flow(owner.node))
            .then(|| self.visible_rect(owner.node, self.bounds(owner.node)?))?
    }

    /// Reserves the mount's maximum number of simultaneous explicit exit snapshots.
    /// Configure the limit once, before starting snapshots.
    pub fn reserve_exit_snapshots(&mut self, limit: usize) -> bool {
        if self.exit_snapshots.queue.is_some() {
            return false;
        }
        if self.exit_snapshots.roots.try_reserve(limit).is_err()
            || self.exit_snapshots.tickets.try_reserve(limit).is_err()
        {
            return false;
        }
        self.exit_snapshots.queue = ExitingSnapshotQueue::with_limit(limit);
        self.exit_snapshots.queue.is_some()
    }

    /// Retains the last presentation of a branch while its exit tracks settle.
    /// A failed reservation leaves the branch live. The owner reports remaining tracks
    /// and the next frame boundary reclaims a settled snapshot.
    pub fn begin_exit_snapshot(
        &mut self,
        root: NodeId,
        active_tracks: u32,
    ) -> Option<ExitSnapshotId> {
        let occupant = self.occupant_id(root)?;
        if active_tracks == 0
            || self.is_exiting_subtree(root)
            || self
                .exit_snapshots
                .roots
                .keys()
                .any(|node| self.is_lexically_within(node, root))
        {
            return None;
        }
        let id = self
            .exit_snapshots
            .queue
            .as_mut()?
            .push(occupant, active_tracks)
            .ok()?;
        self.exit_snapshots.tickets.insert(root, id);
        self.set_pseudo_state(root, PseudoState::EXITING | PseudoState::ENDING, true);
        Some(id)
    }

    /// Reports the authoritative active track count for an explicit exit.
    pub fn set_exit_snapshot_remaining_tracks(
        &mut self,
        id: ExitSnapshotId,
        remaining: u32,
    ) -> bool {
        self.exit_snapshots
            .queue
            .as_mut()
            .is_some_and(|queue| queue.set_remaining_tracks(id, remaining))
    }

    /// Reopens an explicit snapshot in place and revokes its old completion ticket.
    pub fn cancel_exit_snapshot(&mut self, id: ExitSnapshotId) -> bool {
        let root = self
            .exit_snapshots
            .tickets
            .iter()
            .find_map(|(root, &ticket)| (ticket == id).then_some(root));
        let Some(root) = root else {
            return false;
        };
        self.cancel_exit(root);
        true
    }

    /// Whether this node or a lexical ancestor is retained in an exit presentation.
    pub fn is_exiting_snapshot(&self, id: NodeId) -> bool {
        !self.exit_snapshots.roots.is_empty()
            && std::iter::successors(Some(id), |&node| self.parent(node))
                .any(|node| self.exit_snapshots.roots.contains_key(node))
    }

    /// Frozen layout-space bounds for an exit presentation root or its separately presented portal.
    pub fn exit_snapshot_bounds(&self, id: NodeId) -> Option<Rect> {
        self.exit_snapshots
            .roots
            .get(id)
            .and_then(|bounds| *bounds)
            .or_else(|| self.exit_snapshots.layers.get(id).map(|layer| layer.bounds))
    }

    pub(crate) fn exit_snapshot_portal_space(&self, id: NodeId) -> Option<PortalPaintSpace> {
        self.exit_snapshots.layers.get(id)?.portal_space
    }

    pub(crate) fn has_explicit_exit_snapshot(&self, root: NodeId) -> bool {
        self.exit_snapshots.tickets.contains_key(root)
    }

    pub(crate) fn is_lexically_within(&self, node: NodeId, root: NodeId) -> bool {
        std::iter::successors(Some(node), |&node| self.parent(node)).any(|node| node == root)
    }

    pub(crate) fn freeze_exit_presentation(&mut self, root: NodeId) {
        let bounds = self.last_exit_bounds(root);
        self.freeze_paint_for_exit(root);
        // Capture the portal projection before withdrawing the opener's eligibility.
        for layer in self.layers.paint_order() {
            let id = layer.root;
            if !self.is_lexically_within(id, root) || self.exit_snapshots.layers.contains_key(id) {
                continue;
            }
            let Some(bounds) = self.last_exit_bounds(id) else {
                continue;
            };
            // Placement already sampled the portal and its host. The opener may have
            // lost interaction when the containing branch entered exit.
            let portal_space = self.portal_space(id).zip(
                self.layer_surface(id)
                    .and_then(|surface| self.placement_viewport(surface)),
            );
            self.exit_snapshots.layers.insert(
                id,
                FrozenLayer {
                    bounds,
                    portal_space,
                },
            );
        }
        self.exit_snapshots.roots.insert(root, bounds);
        let mut revoked = (self.has_explicit_exit_snapshot(root) && self.has_input_output())
            .then(|| std::mem::take(&mut self.exit_snapshots.revoked_routes));
        self.walk_exit_presentation(root, |tree, node| {
            if let Some(revoked) = &mut revoked {
                revoked.insert(node);
            }
            tree.freeze_typography_for_exit(node);
            tree.exclude_exiting_snapshot_from_layout(node);
            tree.mark_subtree_paint(node);
            tree.clear_semantic_announcement_for_exit(node);
            tree.mark_semantics(node);
            if tree.layers.is_layer_root(node) {
                if node != root {
                    tree.invalidate_command_scope(node);
                }
                if let Some(parent) = tree.state_parent(node) {
                    tree.mark_semantics(parent);
                }
            }
        });
        if let Some(mut revoked) = revoked {
            self.retire_recycled_output(&revoked);
            revoked.clear();
            self.exit_snapshots.revoked_routes = revoked;
        }
        self.invalidate_affines();
    }

    pub(crate) fn thaw_exit_presentation(&mut self, root: NodeId) {
        self.retire_explicit_exit_ticket(root);
        if self.exit_snapshots.roots.remove(root).is_none() {
            return;
        }
        self.thaw_paint_for_exit(root);
        self.walk_exit_presentation(root, |tree, node| {
            if tree.is_exiting_snapshot(node) {
                return;
            }
            tree.exit_snapshots.layers.remove(node);
            tree.thaw_typography_for_exit(node);
            tree.restore_exiting_snapshot_to_layout(node);
            tree.mark_subtree_paint(node);
            tree.mark_semantics(node);
            if tree.layers.is_layer_root(node)
                && let Some(parent) = tree.state_parent(node)
            {
                tree.mark_semantics(parent);
            }
        });
        self.rotate_semantic_ids(root);
        self.refresh_theme_subtree_if_used(root);
        self.invalidate_affines();
    }

    fn last_exit_bounds(&self, root: NodeId) -> Option<Rect> {
        // Fresh nodes have a default box before layout or manual bounds publication.
        self.bounds(root)
            .filter(|bounds| *bounds != Rect::default() || self.layout_view(root).is_some())
    }

    fn walk_exit_presentation(&mut self, root: NodeId, mut enter: impl FnMut(&mut Self, NodeId)) {
        let mut stack = std::mem::take(&mut self.exit_snapshots.walk);
        enter(self, root);
        stack.push((root, 0));
        while let Some((node, child)) = stack.last_mut() {
            if let Some(&id) = self.children(*node).get(*child) {
                *child += 1;
                enter(self, id);
                stack.push((id, 0));
            } else {
                stack.pop();
            }
        }
        self.exit_snapshots.walk = stack;
    }

    pub(crate) fn forget_frozen_layer(&mut self, root: NodeId) {
        self.exit_snapshots.layers.remove(root);
    }

    pub(super) fn forget_exit_presentation(&mut self, root: NodeId) {
        self.exit_snapshots.roots.remove(root);
        self.forget_frozen_layer(root);
        self.retire_explicit_exit_ticket(root);
    }

    pub(crate) fn retire_explicit_exit_ticket(&mut self, root: NodeId) {
        if let Some(id) = self.exit_snapshots.tickets.remove(root)
            && let Some(queue) = &mut self.exit_snapshots.queue
        {
            queue.retain(|ticket, _| ticket != id);
        }
    }

    pub(super) fn reclaim_exit_snapshots(&mut self) {
        let Some(mut queue) = self.exit_snapshots.queue.take() else {
            return;
        };
        let mut reclaimed = false;
        for (id, occupant) in queue.reclaim_finished_with_ids() {
            let root = occupant.node;
            if self.exit_snapshots.tickets.get(root) != Some(&id) {
                continue;
            }
            self.exit_snapshots.tickets.remove(root);
            if occupant.is_live_in(self) && self.pseudo_state(root).contains(PseudoState::EXITING) {
                reclaimed |= self.remove_subtree(root);
            }
        }
        // Removing a branch can also cancel tickets belonging to its attached layers.
        if reclaimed {
            queue
                .retain(|id, occupant| self.exit_snapshots.tickets.get(occupant.node) == Some(&id));
        }
        self.exit_snapshots.queue = Some(queue);
    }
}
