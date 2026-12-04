use super::RoutingReason;
use crate::{
    NodeId, PointerFilter, UiTree, semantics::SemanticsFlags, spatial::TransformSpace,
    tree::accessors,
};
use fret_render::Rect;
use smallvec::SmallVec;

/// Refines a node's shape in coordinates relative to its untransformed top-left corner.
pub type HitFilter<'a> = dyn Fn(NodeId, [f32; 2]) -> bool + 'a;

impl UiTree {
    accessors! {
        /// Hit-tests the tree and its layers in reverse paint order.
        pub fn hit_test(&self, root: NodeId, point: [f32; 2]) -> Option<NodeId> = self.hit_test_with(root, point, None);
        pub fn hit_test_with(&self, root: NodeId, point: [f32; 2], filter: Option<&HitFilter<'_>>) -> Option<NodeId> =
            self.layer_hit::<false>(root, point, filter).0;
        /// Picks the frontmost visible node, including visual-only nodes.
        pub fn inspect_hit_test(&self, root: NodeId, point: [f32; 2]) -> Option<NodeId> = self.layer_hit::<true>(root, point, None).0;
    }
    pub(super) fn layer_hit<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> (Option<NodeId>, Option<NodeId>) {
        self.layer_hit_with_menu_filter::<INSPECT, false>(root, point, filter, None, &|_, _| {})
    }

    pub(super) fn dispatch_hit<const TRACE: bool>(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> (Option<NodeId>, Option<NodeId>) {
        if TRACE {
            let block = std::cell::Cell::new(None);
            let picked = self.layer_hit_with_menu_filter::<false, true>(
                root,
                point,
                filter,
                None,
                &|id, reason| {
                    if block.get().is_none() {
                        block.set(Some((id, reason)));
                    }
                },
            );
            self.trace_hit_path(root, picked.0);
            if let Some((id, reason)) = block.get() {
                self.trace_decision(reason, Some(id), None);
            }
            picked
        } else {
            self.layer_hit::<false>(root, point, filter)
        }
    }

    pub(super) fn hit_below_menu(
        &self,
        root: NodeId,
        shield: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        let menu_group = self.layers().menu_group(shield)?;
        self.layer_hit_with_menu_filter::<false, false>(
            root,
            point,
            filter,
            Some(menu_group),
            &|_, _| {},
        )
        .0
    }

    fn layer_hit_with_menu_filter<const INSPECT: bool, const TRACE: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        skipped_menu: Option<NodeId>,
        blocked: &impl Fn(NodeId, RoutingReason),
    ) -> (Option<NodeId>, Option<NodeId>) {
        if !point.into_iter().all(f32::is_finite)
            || self.surface_mapping(root).is_some_and(|mapping| {
                mapping.has_letterbox() && !mapping.contains_logical_point(point)
            })
            || (!INSPECT && !self.is_available(root))
            || (INSPECT && self.has_presentation_flag(root, SemanticsFlags::HIDDEN))
        {
            return (None, None);
        }
        let scope = if INSPECT {
            None
        } else {
            self.pointer_scope(root).filter(|&scope| {
                skipped_menu.is_none_or(|menu| {
                    self.layers().menu_group(self.routed_root(scope)) != Some(menu)
                })
            })
        };
        let hit = |id| self.hit_branch_in::<INSPECT, TRACE>(id, point, filter, scope, blocked);
        let modal = if INSPECT {
            None
        } else {
            self.active_modal(root).map(|layer| layer.root)
        };
        let mut shield = None;
        let mut menu_group = None;
        for layer in self.surface_layers(root).rev() {
            if !INSPECT
                && (!layer.occlude
                    || !self.eligibility(layer.root).is_focus_eligible()
                    || skipped_menu
                        .is_some_and(|menu| self.layers().menu_group(layer.root) == Some(menu))
                    || menu_group
                        .is_some_and(|group| self.layers().menu_group(layer.root) != Some(group)))
            {
                continue;
            }
            if INSPECT
                && self.has_presentation_flag(
                    layer.root,
                    SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::HIDDEN,
                )
            {
                continue;
            }
            if !INSPECT && layer.kind.traps_focus() {
                shield.get_or_insert(layer.root);
                menu_group = self.layers().menu_group(layer.root);
            }
            if let Some(target) = hit(layer.root) {
                return (Some(target), shield.or(modal).or(scope));
            }
            if shield.is_some() && menu_group.is_none() {
                break;
            }
        }
        if shield.is_some() {
            return (None, shield);
        }
        (hit(root), scope)
    }
    pub(super) fn hit_branch<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        self.hit_branch_in::<INSPECT, false>(root, point, filter, None, &|_, _| {})
    }

    fn hit_branch_in<const INSPECT: bool, const TRACE: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        scope: Option<NodeId>,
        blocked: &impl Fn(NodeId, RoutingReason),
    ) -> Option<NodeId> {
        enum Visit {
            Branch(NodeId, Rect, TransformSpace),
            Sibling(NodeId, usize, [f32; 2], TransformSpace),
            Target(NodeId, [f32; 2], Rect),
        }
        let mut scope_path = SmallVec::<[NodeId; 16]>::new();
        if let Some(mut descendant) = scope {
            while descendant != root {
                scope_path.push(descendant);
                descendant = self.route_parent(descendant)?;
            }
        }
        let mut pending = SmallVec::<[Visit; 32]>::new();
        let mut siblings = SmallVec::<[(NodeId, usize); 16]>::new();
        let root_bounds = self.bounds(root)?;
        let has_clip_paths = !self.styles.clip_paths.is_empty();
        let world = self
            .space_for_bounds(root, root_bounds)
            .unwrap_or(TransformSpace::IDENTITY);
        pending.push(Visit::Branch(root, root_bounds, world));
        let child_branch = |child, origin, space: TransformSpace| {
            let bounds = self.local_bounds(child)?.translated(origin);
            let world = self
                .space_for_bounds(child, bounds)
                .map_or(space, |local| space.compose(local));
            Some(Visit::Branch(child, bounds, world))
        };
        while let Some(visit) = pending.pop() {
            let (id, bounds, world) = match visit {
                Visit::Branch(id, bounds, world) => (id, bounds, world),
                Visit::Sibling(parent, end, origin, space) => {
                    let Some(index) = end.checked_sub(1) else {
                        continue;
                    };
                    pending.push(Visit::Sibling(parent, index, origin, space));
                    let child = self.children(parent)[index];
                    if !self.layers().is_layer_root(child)
                        && let Some(branch) = child_branch(child, origin, space)
                    {
                        pending.push(branch);
                    }
                    continue;
                }
                Visit::Target(id, local, bounds) => {
                    if self.hit_target::<INSPECT, TRACE>(id, local, bounds, filter, blocked) {
                        return Some(id);
                    }
                    continue;
                }
            };
            let eligibility = self.eligibility(id);
            if if INSPECT {
                !eligibility.is_inspectable()
            } else {
                !eligibility.is_pointer_branch()
            } {
                if TRACE
                    && self.styles.flags[id].pointer_filter == PointerFilter::IgnoreTree
                    && world
                        .unproject(point)
                        .is_some_and(|[x, y]| bounds.contains(x, y))
                {
                    blocked(id, RoutingReason::PointerFilter);
                }
                continue;
            }
            let layout_point = world.unproject(point);
            if layout_point.is_none() && world.affine().is_some() {
                continue;
            }
            if has_clip_paths
                && let Some(path) = self.styles.clip_paths.get(id)
                && !layout_point.is_some_and(|point| {
                    path.resolve(bounds)
                        .is_some_and(|polygon| polygon.contour().contains(point))
                })
            {
                if TRACE && layout_point.is_some_and(|[x, y]| bounds.contains(x, y)) {
                    blocked(id, RoutingReason::Clip);
                }
                continue;
            }
            let origin = [bounds.x, bounds.y];
            if TRACE
                && self.styles.flags[id].pointer_filter == PointerFilter::IgnoreSelf
                && layout_point.is_some_and(|[x, y]| bounds.contains(x, y))
            {
                blocked(id, RoutingReason::PointerFilter);
            }
            if scope_path.is_empty()
                && (INSPECT || eligibility.is_pointer_hittable())
                && let Some(layout_point) = layout_point
            {
                let local = [layout_point[0] - origin[0], layout_point[1] - origin[1]];
                let local_bounds = Rect::new(0.0, 0.0, bounds.width, bounds.height);
                pending.push(Visit::Target(id, local, local_bounds));
            }
            if self.child_clip_shape(id, bounds).is_some_and(|shape| {
                !layout_point.is_some_and(|point| {
                    shape.resolve(self.space_snap(root, world)).contains(point)
                })
            }) {
                if TRACE && !self.children(id).is_empty() {
                    blocked(id, RoutingReason::Clip);
                }
                continue;
            }
            let space = self.child_space(id, world);
            if let Some(child) = scope_path.pop() {
                pending.extend(child_branch(child, origin, space));
            } else if self.has_non_zero_z(id) {
                siblings.clear();
                siblings.extend(
                    self.inline_children(id)
                        .enumerate()
                        .map(|(index, id)| (id, index)),
                );
                siblings
                    .sort_unstable_by_key(|&(id, index)| (self.styles.flags[id].z_index, index));
                pending.extend(
                    siblings
                        .iter()
                        .filter_map(|&(child, _)| child_branch(child, origin, space)),
                );
            } else if !self.children(id).is_empty() {
                pending.push(Visit::Sibling(id, self.children(id).len(), origin, space));
            }
        }
        None
    }

    fn hit_target<const INSPECT: bool, const TRACE: bool>(
        &self,
        id: NodeId,
        local: [f32; 2],
        bounds: Rect,
        filter: Option<&HitFilter<'_>>,
        blocked: &impl Fn(NodeId, RoutingReason),
    ) -> bool {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return false;
        }
        let inside = bounds.contains(local[0], local[1]);
        if INSPECT {
            return inside;
        }
        let size = [bounds.width, bounds.height];
        let corners = self.styles.visual[id].corners;
        let hit = if let Some(&edges) = self.styles.hit_slops.get(id) {
            let slop = self.resolve_hit_slop(id, edges, bounds);
            let [x, y] = [
                slop_coordinate(local[0], size[0], slop.left, slop.right),
                slop_coordinate(local[1], size[1], slop.top, slop.bottom),
            ];
            bounds.contains(x, y)
                && rounded_hit(corners, size, [x, y])
                && (inside
                    || self
                        .bounds(id)
                        .is_some_and(|rect| self.visible_rect(id, rect).is_some()))
        } else {
            inside && rounded_hit(corners, size, local)
        };
        if !hit {
            return false;
        }
        let accepted = filter.is_none_or(|filter| filter(id, local));
        if TRACE && !accepted {
            blocked(id, RoutingReason::PointerFilter);
        }
        accepted
    }
}

// Find the nearest point to the shape's center reachable within the slop on this axis.
fn slop_coordinate(point: f32, extent: f32, before: f32, after: f32) -> f32 {
    let center = extent * 0.5;
    if point < center {
        (point + before).min(center)
    } else {
        (point - after).max(center)
    }
}

fn rounded_hit(corners: fret_render::Corners, [width, height]: [f32; 2], [x, y]: [f32; 2]) -> bool {
    let (half_width, half_height) = (width * 0.5, height * 0.5);
    let (x, y) = (x - half_width, y - half_height);
    let radius = match (x >= 0.0, y >= 0.0) {
        (false, false) => corners.top_left,
        (true, false) => corners.top_right,
        (true, true) => corners.bottom_right,
        (false, true) => corners.bottom_left,
    }
    .clamp(0.0, half_width.min(half_height));
    if radius <= 0.0 || !radius.is_finite() {
        return true;
    }
    let dx = (x.abs() - half_width + radius).max(0.0) / radius;
    let dy = (y.abs() - half_height + radius).max(0.0) / radius;
    dx * dx + dy * dy <= 1.0
}
