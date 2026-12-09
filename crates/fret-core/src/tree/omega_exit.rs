use rustc_hash::FxHashSet;
use slotmap::SparseSecondaryMap;

use fret_render::{ClipBox, Rect};

use crate::omega::{ExitSnapshotId, ExitingSnapshotQueue};
use crate::{NodeId, PseudoState, UiTree, spatial::TransformSpace};

type PortalPaintSpace = ((TransformSpace, Option<ClipBox>), Rect);

#[derive(Debug)]
struct FrozenLayer {
    bounds: Rect,
    portal_space: Option<PortalPaintSpace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExitTicket {
    root: NodeId,
    generation: u64,
}

#[derive(Debug, Default)]
pub(super) struct ExitSnapshots {
    queue: Option<ExitingSnapshotQueue<ExitTicket>>,
    tickets: SparseSecondaryMap<NodeId, (ExitSnapshotId, u64)>,
    roots: SparseSecondaryMap<NodeId, Rect>,
    layers: SparseSecondaryMap<NodeId, FrozenLayer>,
    walk: Vec<(NodeId, usize)>,
    revoked_routes: FxHashSet<NodeId>,
}

impl UiTree {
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
        if active_tracks == 0
            || !self.links.contains_key(root)
            || self.is_exiting_snapshot(root)
            || self
                .exit_snapshots
                .roots
                .keys()
                .any(|node| self.is_lexically_within(node, root))
        {
            return None;
        }
        let generation = super::next_identity();
        let id = self
            .exit_snapshots
            .queue
            .as_mut()?
            .push(ExitTicket { root, generation }, active_tracks)
            .ok()?;
        self.exit_snapshots.tickets.insert(root, (id, generation));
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
            .tickets
            .values()
            .any(|&(ticket, _)| ticket == id)
            && self
                .exit_snapshots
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
            .find_map(|(root, &(ticket, _))| (ticket == id).then_some(root));
        let Some(root) = root else {
            return false;
        };
        self.cancel_exit(root);
        true
    }

    /// Whether this node or a lexical ancestor is retained for exit paint.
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
            .copied()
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
        let Some(bounds) = self.bounds(root) else {
            return;
        };
        self.freeze_omega_paint_for_exit(root);
        let explicit = self.has_explicit_exit_snapshot(root);
        // Capture the portal projection before withdrawing the opener's eligibility.
        for layer in self.layers.paint_order() {
            let id = layer.root;
            if !self.is_lexically_within(id, root) || self.exit_snapshots.layers.contains_key(id) {
                continue;
            }
            let Some(bounds) = self.bounds(id) else {
                continue;
            };
            let portal_space = if (explicit || id == root) && self.portal_is_live(id) {
                self.portal_space(id).zip(
                    self.layer_surface(id)
                        .and_then(|surface| self.placement_viewport(surface)),
                )
            } else {
                None
            };
            self.exit_snapshots.layers.insert(
                id,
                FrozenLayer {
                    bounds,
                    portal_space,
                },
            );
        }
        self.exit_snapshots.roots.insert(root, bounds);
        let mut revoked = (explicit && self.has_input_output())
            .then(|| std::mem::take(&mut self.exit_snapshots.revoked_routes));
        self.walk_exit_presentation(root, |tree, node| {
            if let Some(revoked) = &mut revoked {
                revoked.insert(node);
            }
            tree.freeze_omega_typography_for_exit(node);
            tree.exclude_exiting_snapshot_from_layout(node);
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
        if self.exit_snapshots.roots.remove(root).is_none() {
            return;
        }
        self.retire_explicit_exit_ticket(root);
        self.thaw_omega_paint_for_exit(root);
        self.walk_exit_presentation(root, |tree, node| {
            if tree.is_exiting_snapshot(node) {
                return;
            }
            tree.exit_snapshots.layers.remove(node);
            tree.thaw_omega_typography_for_exit(node);
            tree.restore_exiting_snapshot_to_layout(node);
            tree.mark_semantics(node);
            if tree.layers.is_layer_root(node)
                && let Some(parent) = tree.state_parent(node)
            {
                tree.mark_semantics(parent);
            }
        });
        self.rotate_semantic_ids(root);
        self.refresh_omega_theme_subtree(root);
        self.invalidate_affines();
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

    pub(super) fn forget_exit_presentation(&mut self, root: NodeId) {
        self.exit_snapshots.roots.remove(root);
        self.exit_snapshots.layers.remove(root);
        self.retire_explicit_exit_ticket(root);
    }

    fn retire_explicit_exit_ticket(&mut self, root: NodeId) {
        if let Some((id, _)) = self.exit_snapshots.tickets.remove(root)
            && let Some(queue) = &mut self.exit_snapshots.queue
        {
            queue.set_remaining_tracks(id, 0);
        }
    }

    pub(super) fn reclaim_exit_snapshots(&mut self) {
        let Some(mut queue) = self.exit_snapshots.queue.take() else {
            return;
        };
        for ExitTicket { root, generation } in queue.reclaim_finished() {
            if self
                .exit_snapshots
                .tickets
                .get(root)
                .is_some_and(|&(_, current)| current == generation)
            {
                let _ = self.remove_subtree(root);
            }
        }
        self.exit_snapshots.queue = Some(queue);
    }
}
