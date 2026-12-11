use std::sync::{
    Arc, Weak,
    atomic::{AtomicUsize, Ordering},
};

use smallvec::SmallVec;

use crate::{NodeId, TreeError, UiTree, behaviors::scope::ScopeKind, lifecycle::LayerClose};

use super::{
    DismissOpenBinding, DismissOpenBindings, DismissReason, Layer, LayerKind, authored_within,
};

/// An admitted timer for a restricted mount. Dropping it returns the slot.
#[derive(Debug)]
pub struct MountTimer(Arc<AtomicUsize>);

impl Drop for MountTimer {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
pub(super) struct MountScope {
    max_overlays: usize,
    max_timers: usize,
    pub(super) overlays: usize,
    timers: Arc<AtomicUsize>,
    lifetime: Weak<()>,
    retired: bool,
}

impl UiTree {
    /// Installs limits on a restricted mount root. The root identity is scoped to this tree.
    /// A reduced limit must accommodate existing reservations.
    #[doc(hidden)]
    pub fn set_mount_interaction_limits(
        &mut self,
        root: NodeId,
        lifetime: Weak<()>,
        max_overlays: usize,
        max_timers: usize,
    ) -> Result<(), TreeError> {
        self.kind(root).ok_or(TreeError::MissingNode)?;
        self.check_mount_interaction_limits(root, max_overlays, max_timers)?;
        let installing = !self.layers.mounts.contains_key(&root);
        let adopting: SmallVec<[_; 4]> = if installing {
            self.layers_adopted_by(root).collect()
        } else {
            SmallVec::new()
        };
        self.validate_adopted_layer_placements(root, &adopting)?;
        self.register_retained_scope(
            root,
            ScopeKind::Mount,
            Some(self.interaction_root(root)),
            Default::default(),
        );
        let scope = self
            .layers
            .mounts
            .entry(root)
            .or_insert_with(|| MountScope {
                overlays: adopting.len(),
                ..MountScope::default()
            });
        scope.retired = false;
        scope.lifetime = lifetime;
        scope.max_overlays = max_overlays;
        scope.max_timers = max_timers;
        for &(layer, previous) in &adopting {
            if let Some(scope) = previous.and_then(|owner| self.layers.mounts.get_mut(&owner)) {
                scope.overlays -= 1;
            }
            self.scope_tree.assign_layer_mount(layer, Some(root));
            self.revoke_layer_dismissal(layer, crate::tree::next_identity());
        }
        for &(layer, _) in &adopting {
            self.adopt_dismiss_open_bindings(layer, root);
            self.refresh_layer_scope_parent(layer);
        }
        if installing && !self.layers.open.is_empty() {
            self.reconcile_mount_layer_links(
                |tree, node| tree.mount_scope(node) == Some(root),
                |_, _| true,
            );
            for (layer, _) in adopting {
                if self.layers.is_positioned(layer) && !self.layer_is_retiring(layer) {
                    self.request_layer_placement_update(layer);
                }
            }
            self.layers_changed(root);
            self.reconcile_active_pointer_hover();
        }
        Ok(())
    }

    fn adopt_dismiss_open_bindings(&mut self, layer: NodeId, mount: NodeId) {
        let Some(entry) = self.layers.open_layer(layer) else {
            return;
        };
        let adopt = |binding: Option<DismissOpenBinding>| {
            let original = binding?;
            if self.mount_scope(original.occupant.node) != Some(mount) {
                return None;
            }
            let adopted = DismissOpenBinding {
                mount: Some(mount),
                ..original
            };
            // A stale snapshot still identifies the occupant for presentation updates.
            self.dismiss_open_binding(adopted.occupant, Some(mount))
                .filter(|&current| current == adopted)
                .or(Some(original))
        };
        let bindings = DismissOpenBindings {
            target: adopt(entry.dismiss_open_bindings.target),
            settled_root: adopt(entry.dismiss_open_bindings.settled_root),
        };
        if let Some(entry) = self.layers.open_layer_mut(layer) {
            entry.dismiss_open_bindings = bindings;
        }
    }

    fn validate_adopted_layer_placements(
        &mut self,
        mount: NodeId,
        adopting: &[(NodeId, Option<NodeId>)],
    ) -> Result<(), TreeError> {
        for &(layer, _) in adopting {
            self.scope_tree.assign_layer_mount(layer, Some(mount));
        }
        let result = adopting.iter().try_for_each(|&(layer, previous)| {
            let dependencies = self.layers.placement_dependencies(layer, Some(mount));
            if !self.layer_is_retiring(layer)
                && dependencies != self.layers.placement_dependencies(layer, previous)
            {
                self.validate_placement_graph(layer, dependencies, &[])?;
            }
            Ok(())
        });
        for &(layer, previous) in adopting {
            self.scope_tree.assign_layer_mount(layer, previous);
        }
        result
    }

    #[doc(hidden)]
    pub fn check_mount_interaction_limits(
        &self,
        root: NodeId,
        max_overlays: usize,
        max_timers: usize,
    ) -> Result<(), TreeError> {
        if let Some(scope) = self.layers.mounts.get(&root) {
            if scope.overlays > max_overlays {
                return Err(TreeError::MountOverlayLimit(max_overlays));
            }
            if scope.timers.load(Ordering::Relaxed) > max_timers {
                return Err(TreeError::MountTimerLimit(max_timers));
            }
        } else if self.layers_adopted_by(root).nth(max_overlays).is_some() {
            return Err(TreeError::MountOverlayLimit(max_overlays));
        }
        Ok(())
    }

    /// Read-only preflight verifying whether the mount owning `node` can admit `extra` new layers.
    #[doc(hidden)]
    pub fn check_mount_overlay_growth(&self, node: NodeId, extra: usize) -> Result<(), TreeError> {
        self.kind(node).ok_or(TreeError::MissingNode)?;
        let Some(root) = self.mount_scope(node) else {
            return Ok(());
        };
        let Some(scope) = self.layers.mounts.get(&root) else {
            return Ok(());
        };
        if scope.lifetime.strong_count() == 0 {
            return Err(TreeError::MountRetired);
        }
        if scope
            .overlays
            .checked_add(extra)
            .is_none_or(|total| total > scope.max_overlays)
        {
            return Err(TreeError::MountOverlayLimit(scope.max_overlays));
        }
        Ok(())
    }

    fn layers_adopted_by(
        &self,
        root: NodeId,
    ) -> impl Iterator<Item = (NodeId, Option<NodeId>)> + '_ {
        self.layers.paint_order().filter_map(move |layer| {
            let previous = self.layer_mount(layer.root);
            (previous != Some(root)
                && self
                    .layer_lexical_mount(layer, |node| self.lexical_mount_scope(node, Some(root)))
                    == Some(root))
            .then_some((layer.root, previous))
        })
    }

    fn layer_lexical_mount(
        &self,
        layer: Layer,
        lexical_owner: impl Fn(NodeId) -> Option<NodeId>,
    ) -> Option<NodeId> {
        let mut node = layer.root;
        let mut entry = Some(layer);
        for _ in 0..=self.layers.open.len() {
            if let Some(owner) = lexical_owner(node) {
                return Some(owner);
            }
            let anchor = entry
                .filter(|layer| layer.kind == LayerKind::Tooltip)
                .and_then(|layer| layer.anchor)?;
            node = anchor;
            entry = self.layers.layer(self.routed_root(anchor));
        }
        None
    }

    pub(crate) fn close_layers_changing_mount(
        &mut self,
        root: NodeId,
        parent: Option<NodeId>,
    ) -> bool {
        if self.layers.mounts.is_empty() || self.layers.open.is_empty() {
            return false;
        }
        let outer_mounts = |parent: Option<NodeId>| {
            (
                parent.and_then(|node| self.lexical_mount_scope(node, None)),
                parent.and_then(|node| self.mount_scope(node)),
            )
        };
        let (next_lexical, next_effective) = outer_mounts(parent);
        if self.layers.mounts.contains_key(&root)
            || outer_mounts(self.parent(root)) == (next_lexical, next_effective)
        {
            return false;
        }
        let next_mount = |node, skip_layer: NodeId| {
            let mut cursor = Some(node);
            while let Some(id) = cursor {
                if self.layers.mounts.contains_key(&id) {
                    return Some(id);
                }
                if id == root {
                    return if node == skip_layer {
                        next_lexical
                    } else {
                        next_effective
                    };
                }
                if id != skip_layer && self.layers.is_layer_root(id) {
                    return self.layer_mount(id);
                }
                cursor = self.parent(id);
            }
            None
        };
        let changed: SmallVec<[_; 4]> = self
            .layers
            .paint_order()
            .filter_map(|layer| {
                (self.layer_mount(layer.root)
                    != self.layer_lexical_mount(layer, |node| next_mount(node, layer.root)))
                .then_some(layer.root)
            })
            .collect();
        if !changed.is_empty() {
            let recoveries = self.close_layers_where(None, LayerClose::Cancel, |_, layer| {
                changed.contains(&layer)
            });
            self.restore_layer_focus(recoveries, |tree, node| !authored_within(tree, node, root));
        }
        true
    }

    pub(crate) fn reconcile_reparented_mount_layer_links(&mut self, root: NodeId) {
        self.reconcile_mount_layer_links(
            |tree, node| authored_within(tree, node, root),
            |tree, node| !authored_within(tree, node, root),
        );
    }

    fn reconcile_mount_layer_links(
        &mut self,
        affected: impl Fn(&Self, NodeId) -> bool,
        restore_focus_to: impl Fn(&Self, NodeId) -> bool,
    ) {
        let invalid: SmallVec<[_; 4]> = self
            .layers
            .open
            .iter()
            .filter_map(|entry| {
                let layer = entry.layer;
                let root = layer.root;
                let owner = self.layer_mount(root);
                let opener = self.stored_layer_opener(root);
                let opener_node = opener.map(|opener| opener.node);
                let parent = layer.parent_layer;
                let dependencies = self.layers.entry_dependencies(entry, owner);
                let panel = dependencies.panel;
                let anchor = dependencies.anchor;
                let detach_anchor = dependencies
                    .detach_anchor
                    .filter(|&node| Some(node) != anchor);
                if ![
                    Some(root),
                    opener_node,
                    parent,
                    panel,
                    anchor,
                    detach_anchor,
                ]
                .into_iter()
                .flatten()
                .any(|node| affected(self, node))
                {
                    return None;
                }
                let surface = entry.surface;
                let exiting = self.layer_is_retiring(root);
                (panel.is_none() && !self.surface_admits_layer_mount(surface, root, owner)
                    || panel.is_some_and(|panel| !self.same_interaction_mount(root, panel))
                    || anchor.is_some_and(|anchor| {
                        !self.layer_anchor_admitted(surface, root, anchor, owner)
                            || self.layers.portals.get(&root).is_some_and(|portal| {
                                !self.is_available(anchor) || !portal.host.admits(self, anchor)
                            })
                    })
                    || detach_anchor.is_some_and(|anchor| {
                        !self.layer_anchor_admitted(surface, root, anchor, owner)
                    })
                    || opener.is_some_and(|opener| {
                        !opener.is_live_in(self)
                            || if exiting {
                                owner.is_some_and(|owner| {
                                    self.mount_scope(opener.node) != Some(owner)
                                })
                            } else {
                                !self.layer_opener_admitted(surface, layer, opener.node, owner)
                            }
                    })
                    || parent.is_some_and(|parent| {
                        if exiting {
                            !self.layer_parent_mount_admitted(parent, opener_node, owner)
                        } else {
                            !self.layer_parent_admitted(surface, root, parent, opener_node, owner)
                        }
                    }))
                .then_some(root)
            })
            .collect();
        if !invalid.is_empty() {
            let recoveries = self
                .close_layers_where(None, LayerClose::Cancel, |_, root| invalid.contains(&root));
            self.restore_layer_focus(recoveries, restore_focus_to);
        }
    }

    pub(super) fn surface_admits_layer_mount(
        &self,
        surface: NodeId,
        root: NodeId,
        mount: Option<NodeId>,
    ) -> bool {
        mount.is_none_or(|mount| {
            if mount == root
                && let Some(parent) = self.parent(root)
            {
                self.anchor_presents_on(surface, parent)
            } else {
                self.anchor_presents_on(surface, mount)
            }
        })
    }

    /// Reserves a timer for the nearest restricted mount owning this node.
    /// Trusted nodes have no mount timer limit and require no reservation.
    pub fn reserve_mount_timer(&self, owner: NodeId) -> Result<Option<MountTimer>, TreeError> {
        self.kind(owner).ok_or(TreeError::MissingNode)?;
        let Some(scope) = self
            .mount_scope(owner)
            .and_then(|root| self.layers.mounts.get(&root))
        else {
            return Ok(None);
        };
        if scope.lifetime.strong_count() == 0 {
            return Err(TreeError::MountRetired);
        }
        let mut count = scope.timers.load(Ordering::Relaxed);
        loop {
            if count >= scope.max_timers {
                return Err(TreeError::MountTimerLimit(scope.max_timers));
            }
            match scope.timers.compare_exchange_weak(
                count,
                count + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(Some(MountTimer(Arc::clone(&scope.timers)))),
                Err(current) => count = current,
            }
        }
    }

    pub(crate) fn mount_scope(&self, node: NodeId) -> Option<NodeId> {
        if self.layers.mounts.is_empty() {
            return None;
        }
        self.lexical_mount_scope(node, None)
            .or_else(|| self.layer_mount(self.routed_root(node)))
    }

    fn lexical_mount_scope(&self, node: NodeId, installing: Option<NodeId>) -> Option<NodeId> {
        std::iter::successors(Some(node), |&node| self.parent(node))
            .find(|node| Some(*node) == installing || self.layers.mounts.contains_key(node))
    }

    /// Reports whether the restricted mount owning `node` still exists.
    pub fn interaction_mount_live(&self, node: NodeId) -> bool {
        self.mount_scope(node).is_none_or(|root| {
            self.live_scope_at(root, ScopeKind::Mount).is_some()
                && self
                    .layers
                    .mounts
                    .get(&root)
                    .is_some_and(|scope| scope.lifetime.strong_count() != 0)
        })
    }

    pub(crate) fn is_expired_mount_root(&self, node: NodeId) -> bool {
        !self.layers.mounts.is_empty()
            && self
                .layers
                .mounts
                .get(&node)
                .is_some_and(|scope| scope.lifetime.strong_count() == 0)
    }

    pub(crate) fn reap_mount_interaction_scopes(&mut self) -> bool {
        let expired: smallvec::SmallVec<[_; 4]> = self
            .layers
            .mounts
            .iter_mut()
            .filter_map(|(&root, scope)| {
                if scope.retired || scope.lifetime.strong_count() != 0 {
                    return None;
                }
                scope.retired = true;
                Some(root)
            })
            .collect();
        for &root in &expired {
            self.scope_tree.deactivate(root, ScopeKind::Mount);
            self.suspend_input(root);
        }
        !expired.is_empty()
    }

    pub(crate) fn forget_mount_interaction_scope(&mut self, root: NodeId) {
        self.layers.mounts.remove(&root);
        self.layers.world_overlay_hosts.remove(&root);
        self.scope_tree.unregister(root, ScopeKind::Mount);
    }

    pub(in crate::behaviors) fn layer_mount_owner(&self, layer: Layer) -> Option<NodeId> {
        self.mount_scope(layer.root).or_else(|| {
            (layer.kind == LayerKind::Tooltip)
                .then_some(layer.anchor)
                .flatten()
                .and_then(|anchor| self.mount_scope(anchor))
        })
    }

    pub(super) fn check_mount_overlay(&self, root: Option<NodeId>) -> Result<(), TreeError> {
        if let Some(scope) = root.and_then(|root| self.layers.mounts.get(&root)) {
            if scope.lifetime.strong_count() == 0 {
                return Err(TreeError::MountRetired);
            }
            if scope.overlays >= scope.max_overlays {
                return Err(TreeError::MountOverlayLimit(scope.max_overlays));
            }
        }
        Ok(())
    }

    pub(in crate::behaviors) fn can_admit_mount_overlay(
        &self,
        layer: Layer,
        replacing: Option<NodeId>,
    ) -> bool {
        let owner = self.layer_mount_owner(layer);
        self.interaction_mount_live(layer.root)
            && match self.check_mount_overlay(owner) {
                Ok(()) => true,
                Err(TreeError::MountOverlayLimit(_)) => replacing.is_some_and(|root| {
                    self.layers.contains(root) && self.layer_mount(root) == owner
                }),
                Err(_) => false,
            }
    }

    /// Reports whether two nodes share the same restricted mount or are both trusted.
    pub fn same_interaction_mount(&self, a: NodeId, b: NodeId) -> bool {
        self.mount_scope(a) == self.mount_scope(b)
    }

    pub(crate) fn mount_interaction_bounds(&self, owner: NodeId) -> Option<fret_render::Rect> {
        self.visible_rect(owner, self.bounds(owner)?)
    }

    /// Reports whether a layer can participate in interaction at this surface-local point.
    pub fn layer_applies_at(&self, root: NodeId, point: [f32; 2]) -> bool {
        if self.layers.is_unprojectable_non_modal(root) {
            return false;
        }
        if self.portal_modal_panel(root).is_some() {
            if !self
                .portal_modal_area(root)
                .is_some_and(|(visible, world, clip)| {
                    visible.contains(point[0], point[1])
                        && world.unproject(point).is_some_and(|point| {
                            clip.resolve(self.space_snap(root, world)).contains(point)
                        })
                })
            {
                return false;
            }
        } else if !self.portal_contains_point(root, point) {
            return false;
        }
        self.layer_mount_applies_at(root, point)
    }

    pub(crate) fn layer_mount_applies_at(&self, root: NodeId, point: [f32; 2]) -> bool {
        self.layer_mount(root).is_none_or(|owner| {
            self.mount_interaction_bounds(owner)
                .is_some_and(|bounds| bounds.contains(point[0], point[1]))
        })
    }

    pub(crate) fn portal_modal_at(
        &self,
        surface: NodeId,
        point: [f32; 2],
        target: Option<NodeId>,
    ) -> Option<Layer> {
        if self.layers.portals.is_empty() {
            return None;
        }
        self.interactive_layers(surface).rfind(|layer| {
            self.portal_modal_panel(layer.root).is_some()
                && target.is_none_or(|target| self.panel_shields_target(*layer, target))
                && self.layer_applies_with_global_scope(surface, *layer)
                && self.layer_applies_at(layer.root, point)
        })
    }

    pub(crate) fn panel_shields_target(&self, panel: Layer, target: NodeId) -> bool {
        self.mount_scope(target)
            .is_none_or(|owner| self.layer_mount(panel.root) == Some(owner))
            || self.layer_matches_mount(panel, Some(target))
    }

    /// Returns the panel-local modal shielding a point, including empty backdrop space.
    pub fn pointer_modal_shield_at(&self, surface: NodeId, point: [f32; 2]) -> Option<Layer> {
        self.portal_modal_at(surface, point, None)
    }

    pub(crate) fn mount_pointer_target(
        &self,
        surface: NodeId,
        hit: Option<NodeId>,
        point: [f32; 2],
    ) -> Option<NodeId> {
        if self.layers.mounts.is_empty() {
            return hit;
        }
        let backdrop = self.dismissal_layers(surface).rev().find_map(|layer| {
            let owner = self.layer_mount(layer.root)?;
            if self.portal_modal_panel(layer.root).is_some()
                || layer.kind == LayerKind::Persistent
                || !(layer.kind.traps_focus()
                    || self.layer_dismisses(layer, layer.outside_dismiss_reason())
                    || self.layer_dismisses(layer, DismissReason::Wheel))
                || !self.layer_applies_with_global_scope(surface, layer)
            {
                return None;
            }
            // A mount root ignores its own hit. Empty backdrop space can hit its parent.
            (hit.is_none_or(|hit| super::authored_within(self, owner, hit))
                && self.is_available(owner)
                && self.layer_applies_at(layer.root, point))
            .then_some(owner)
        });
        backdrop.or(hit)
    }
}
