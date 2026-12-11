use super::{RoutingReason, SkippedHit, trace::TRACE_CAPACITY};
use crate::{
    NodeId, PointerFilter, SeatId, UiTree,
    semantics::SemanticsFlags,
    spatial::{ProjectionDomain, ProjectionSpace, TransformSpace},
    tree::accessors,
};
use fret_render::Rect;
use smallvec::SmallVec;

pub use fret_render::AlphaHitMask;

/// Refines a node's shape in coordinates relative to its untransformed top-left corner.
pub type HitFilter<'a> = dyn Fn(NodeId, [f32; 2]) -> bool + 'a;

/// Samples one node's artwork while leaving other hit candidates eligible.
#[derive(Debug, Clone, Copy)]
pub struct AlphaMaskHitFilter<'a> {
    node: NodeId,
    mask: &'a AlphaHitMask,
}

impl<'a> AlphaMaskHitFilter<'a> {
    /// Applies the alpha mask only when testing the specified node.
    pub fn new(node: NodeId, mask: &'a AlphaHitMask) -> Self {
        Self { node, mask }
    }

    /// Adapts a node-local point to the artwork's UV. Return `None` for areas outside
    /// the painted texture. Capture the texture geometry before mutable dispatch.
    pub fn with_uv(
        self,
        local_to_uv: impl Fn([f32; 2]) -> Option<[f32; 2]> + 'a,
    ) -> impl Fn(NodeId, [f32; 2]) -> bool + 'a {
        move |node, local| {
            node != self.node || local_to_uv(local).is_some_and(|uv| self.mask.hit_uv(uv))
        }
    }
}

enum Hit {
    Body,
    Slop,
}

impl UiTree {
    accessors! {
        /// Hit-tests the tree in reverse paint order, resolving overlapping expanded targets by distance.
        pub fn hit_test(&self, root: NodeId, point: [f32; 2]) -> Option<NodeId> = self.hit_test_with(root, point, None);
        /// Hit-tests a surface-local logical point with an optional refinement of candidate nodes.
        pub fn hit_test_with(&self, root: NodeId, point: [f32; 2], filter: Option<&HitFilter<'_>>) -> Option<NodeId> =
            self.layer_hit::<false>(root, SeatId::PRIMARY, point, filter).0;
        /// Picks the frontmost visible node, including visual-only nodes.
        pub fn inspect_hit_test(&self, root: NodeId, point: [f32; 2]) -> Option<NodeId> = self.layer_hit::<true>(root, SeatId::PRIMARY, point, None).0;
    }
    pub(super) fn layer_hit<const INSPECT: bool>(
        &self,
        root: NodeId,
        seat: SeatId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> (Option<NodeId>, Option<NodeId>) {
        self.layer_hit_with_menu_filter::<INSPECT, false>(
            (root, seat),
            point,
            filter,
            None,
            &|_, _| {},
        )
    }

    pub(super) fn dispatch_hit<const TRACE: bool>(
        &mut self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> (Option<NodeId>, Option<NodeId>) {
        let seat = self.event_seat();
        if TRACE {
            let skipped = std::cell::RefCell::new(SmallVec::<[SkippedHit; 4]>::new());
            let picked = self.layer_hit_with_menu_filter::<false, true>(
                (root, seat),
                point,
                filter,
                None,
                &|id, reason| {
                    let mut skipped = skipped.borrow_mut();
                    if skipped.len() < TRACE_CAPACITY {
                        skipped.push(SkippedHit { node: id, reason });
                    }
                },
            );
            self.trace_hit_path(root, picked.0);
            self.trace_skipped_hits(skipped.into_inner());
            picked
        } else {
            self.layer_hit::<false>(root, seat, point, filter)
        }
    }

    pub(super) fn hit_below_menu(
        &self,
        root: NodeId,
        seat: SeatId,
        shield: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        let menu_group = self.layers().menu_group(shield)?;
        self.layer_hit_with_menu_filter::<false, false>(
            (root, seat),
            point,
            filter,
            Some(menu_group),
            &|_, _| {},
        )
        .0
    }

    fn layer_hit_with_menu_filter<const INSPECT: bool, const TRACE: bool>(
        &self,
        route: (NodeId, SeatId),
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        skipped_menu: Option<NodeId>,
        skipped: &impl Fn(NodeId, RoutingReason),
    ) -> (Option<NodeId>, Option<NodeId>) {
        if self.observer().is_none() {
            return self.pick_layers::<INSPECT, TRACE>(
                route,
                point,
                filter,
                skipped_menu,
                skipped,
                &|| {},
            );
        }
        let visits = std::cell::Cell::new(0);
        let result = self.pick_layers::<INSPECT, TRACE>(
            route,
            point,
            filter,
            skipped_menu,
            skipped,
            &|| visits.set(visits.get() + 1),
        );
        self.observe_hit_visits(visits.get());
        result
    }

    fn pick_layers<const INSPECT: bool, const TRACE: bool>(
        &self,
        route: (NodeId, SeatId),
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        skipped_menu: Option<NodeId>,
        skipped: &impl Fn(NodeId, RoutingReason),
        visit: &impl Fn(),
    ) -> (Option<NodeId>, Option<NodeId>) {
        let (root, seat) = route;
        if !point.into_iter().all(f32::is_finite)
            || !self.overlay_host_contains(root, point)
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
            self.pointer_scope_for_seat(root, seat).filter(|&scope| {
                let scope_root = self.routed_root(scope);
                skipped_menu.is_none_or(|menu| self.layers().menu_group(scope_root) != Some(menu))
            })
        };
        let hit =
            |id| self.hit_branch_in::<INSPECT, TRACE>(id, point, filter, scope, skipped, visit);
        let modal = if INSPECT {
            None
        } else {
            self.active_modal(root)
        };
        let panel_modal = if INSPECT {
            None
        } else {
            self.portal_modal_at(root, point, None)
        };
        let panel_for = |target| {
            let panel = panel_modal?;
            if self.panel_shields_target(panel, target) {
                Some(panel)
            } else {
                self.portal_modal_at(root, point, Some(target))
            }
        };
        let scoped_shield = |target| {
            self.interactive_layers(root).rfind(|layer| {
                self.layer_mount(layer.root).is_some()
                    && self.portal_modal_panel(layer.root).is_none()
                    && self.layer_matches_mount(*layer, Some(target))
                    && self
                        .layer_scope_policy(layer.root)
                        .is_some_and(|policy| policy.pointer)
                    && skipped_menu
                        .is_none_or(|menu| self.layers().menu_group(layer.root) != Some(menu))
            })
        };
        let mut shield = None;
        let mut menu_group = None;
        for layer in self.surface_layers(root).rev() {
            if self.layers().is_placement_hidden(layer.root)
                || !self.portal_is_live(layer.root)
                || self.portal_parent(layer.root).is_some_and(|_| {
                    !self.portal_contains_point(layer.root, point)
                        || !INSPECT
                            && modal
                                .is_some_and(|modal| !self.layer_contains_hit(modal, layer.root))
                })
            {
                continue;
            }
            let blocks_pointer = !INSPECT
                && self
                    .layer_scope_policy(layer.root)
                    .is_some_and(|policy| policy.pointer);
            if !INSPECT
                && (!layer.occlude && !blocks_pointer
                    || !self.eligibility(layer.root).is_interaction_branch()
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
            let extent = self.layer_local_extent(layer.root);
            let panel = panel_for(layer.root);
            if !INSPECT
                && (panel.is_some_and(|panel| !self.layer_contains_hit(panel, layer.root))
                    || extent.is_some()
                        && (!self.interaction_mount_live(layer.root)
                            || !self.layer_mount_applies_at(layer.root, point)
                            || modal
                                .is_some_and(|modal| !self.layer_contains_hit(modal, layer.root))))
            {
                continue;
            }
            if blocks_pointer && extent.is_none() {
                shield.get_or_insert(layer.root);
                menu_group = self.layers().menu_group(layer.root);
            }
            if let Some(target) = hit(layer.root) {
                if !INSPECT && let Some(local) = scoped_shield(target) {
                    if !self.layer_contains_hit(local, target) {
                        continue;
                    }
                    return (
                        Some(target),
                        shield
                            .or(modal.map(|layer| layer.root))
                            .or(scope)
                            .or(Some(local.root)),
                    );
                }
                return (
                    Some(target),
                    shield
                        .or(modal.map(|layer| layer.root))
                        .or(scope)
                        .or(panel.map(|layer| layer.root)),
                );
            }
            if shield.is_some() && menu_group.is_none() {
                break;
            }
        }
        if shield.is_some() {
            return (None, shield);
        }
        let target = hit(root);
        if let Some(panel) = target.map_or(panel_modal, panel_for) {
            return (None, Some(panel.root));
        }
        if !INSPECT
            && let Some(local) = self
                .mount_pointer_target(root, target, point)
                .and_then(scoped_shield)
        {
            return (None, Some(local.root));
        }
        (target, scope)
    }
    pub(super) fn hit_branch<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        self.hit_branch_in::<INSPECT, false>(root, point, filter, None, &|_, _| {}, &|| {})
    }

    fn hit_branch_in<const INSPECT: bool, const TRACE: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
        scope: Option<NodeId>,
        skipped: &impl Fn(NodeId, RoutingReason),
        count_visit: &impl Fn(),
    ) -> Option<NodeId> {
        enum Visit {
            Branch(NodeId, Rect, ProjectionSpace),
            Sibling(NodeId, usize, [f32; 2], ProjectionSpace),
            Target(NodeId, [f32; 2], Rect, TransformSpace),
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
        let mut nearest: Option<(NodeId, f64)> = None;
        let root_bounds = self.bounds(root)?;
        let has_clip_paths = !self.styles.clip_paths.is_empty();
        let grid = self.screen_snap(root);
        let domain = self
            .has_visual_transforms()
            .then_some(ProjectionDomain::Content);
        let base = self
            .portal_space(root)
            .map_or(TransformSpace::IDENTITY, |(panel, _)| panel);
        pending.push(Visit::Branch(root, root_bounds, ProjectionSpace::new(base)));
        let child_branch = |child, origin, space| {
            let bounds = self.local_bounds(child)?.translated(origin);
            Some(Visit::Branch(child, bounds, space))
        };
        while let Some(visit) = pending.pop() {
            count_visit();
            let (id, layout, parent) = match visit {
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
                Visit::Target(id, local, bounds, world) => {
                    let local_bounds = Rect::new(0.0, 0.0, bounds.width, bounds.height);
                    match self.hit_target::<INSPECT, TRACE>(
                        id,
                        local,
                        local_bounds,
                        filter,
                        skipped,
                    ) {
                        Some(Hit::Body) => {
                            // Ordinary hits preserve paint order. For overlapping expanded
                            // targets, a hit on the original shape has zero distance.
                            return Some(if self.styles.hit_slops.contains_key(id) {
                                id
                            } else {
                                nearest.map_or(id, |(target, _)| target)
                            });
                        }
                        Some(Hit::Slop) => {
                            let distance = if local_bounds.contains(local[0], local[1]) {
                                0.0
                            } else {
                                distance_to_bounds(point, bounds, world)
                            };
                            if nearest.is_none_or(|(_, best)| distance < best) {
                                nearest = Some((id, distance));
                            }
                        }
                        None => {}
                    }
                    continue;
                }
            };
            let sample = self.project_box(id, layout, parent, grid, domain);
            let bounds = sample.draw_bounds();
            let world = sample.space.world;
            let eligibility = self.eligibility(id);
            if if INSPECT {
                !eligibility.is_inspectable()
            } else {
                !eligibility.is_pointer_branch() || self.is_expired_mount_root(id)
            } {
                if TRACE
                    && self.styles.flags[id].pointer_filter == PointerFilter::IgnoreTree
                    && world
                        .unproject(point)
                        .is_some_and(|[x, y]| bounds.contains(x, y))
                {
                    skipped(id, RoutingReason::PointerFilter);
                }
                continue;
            }
            let layout_point = world.unproject(point);
            if layout_point.is_none() && world.affine().is_some() {
                continue;
            }
            if has_clip_paths
                && let Some(path) = self.styles.box_clip_path(id)
                && !layout_point.is_some_and(|point| {
                    path.resolve(bounds)
                        .is_some_and(|polygon| polygon.contour().contains(point))
                })
            {
                if TRACE && layout_point.is_some_and(|[x, y]| bounds.contains(x, y)) {
                    skipped(id, RoutingReason::Clip);
                }
                continue;
            }
            let origin = [layout.x, layout.y];
            if TRACE
                && self.styles.flags[id].pointer_filter == PointerFilter::IgnoreSelf
                && layout_point.is_some_and(|[x, y]| bounds.contains(x, y))
            {
                skipped(id, RoutingReason::PointerFilter);
            }
            if scope_path.is_empty()
                && (INSPECT || eligibility.is_pointer_hittable())
                && let Some(layout_point) = layout_point
            {
                let local = [layout_point[0] - bounds.x, layout_point[1] - bounds.y];
                pending.push(Visit::Target(id, local, bounds, world));
            }
            if self
                .child_clip_shape(id, sample.outer)
                .is_some_and(|shape| {
                    !layout_point.is_some_and(|point| {
                        sample.clip(shape).resolve(sample.snap).contains(point)
                    })
                })
            {
                if TRACE && !self.children(id).is_empty() {
                    skipped(id, RoutingReason::Clip);
                }
                continue;
            }
            let space = self.scroll_projection(id, sample.space);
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
        nearest.map(|(id, _)| id)
    }

    fn hit_target<const INSPECT: bool, const TRACE: bool>(
        &self,
        id: NodeId,
        local: [f32; 2],
        bounds: Rect,
        filter: Option<&HitFilter<'_>>,
        skipped: &impl Fn(NodeId, RoutingReason),
    ) -> Option<Hit> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
        let inside = bounds.contains(local[0], local[1]);
        if INSPECT {
            return inside.then_some(Hit::Body);
        }
        let size = [bounds.width, bounds.height];
        let corners = self.styles.resolved_corners(id, self.layout.direction(id));
        let body = inside && rounded_hit(corners, size, local);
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
            body
        };
        if !hit {
            return None;
        }
        let accepted = filter.is_none_or(|filter| filter(id, local));
        if TRACE && !accepted {
            skipped(id, RoutingReason::PointerFilter);
        }
        accepted.then_some(if body { Hit::Body } else { Hit::Slop })
    }
}

fn distance_to_bounds([x, y]: [f32; 2], bounds: Rect, world: TransformSpace) -> f64 {
    let left = bounds.x;
    let top = bounds.y;
    let right = left + bounds.width;
    let bottom = top + bounds.height;
    if world == TransformSpace::IDENTITY {
        let dx = f64::from((left - x).max(x - right).max(0.0));
        let dy = f64::from((top - y).max(y - bottom).max(0.0));
        return dx * dx + dy * dy;
    }
    let vertices = [[left, top], [right, top], [right, bottom], [left, bottom]]
        .map(|point| world.point(point));
    (0..4)
        .filter_map(|index| {
            let [ax, ay] = vertices[index]?.map(f64::from);
            let [bx, by] = vertices[(index + 1) % 4]?.map(f64::from);
            let (dx, dy) = (bx - ax, by - ay);
            let (px, py) = (f64::from(x) - ax, f64::from(y) - ay);
            let length_squared = dx * dx + dy * dy;
            let t = if length_squared > 0.0 {
                ((px * dx + py * dy) / length_squared).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Some((px - t * dx).powi(2) + (py - t * dy).powi(2))
        })
        .fold(f64::INFINITY, f64::min)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionId, DispatchOptions, NodeKind, NodeStyle, PointerButton, PointerId, Ray3,
        SurfaceMapping, UiAction, WorldPointerRouter, WorldPointerTarget, WorldUiPanel,
        WorldUiQuad, input::PointerPhase,
    };
    use fret_render::{TextureFit, TextureId, UvRect, map_sprite_local_to_uv};

    #[test]
    fn alpha_mask_passes_transparent_hud_clicks_and_panel_rays_to_scene() {
        use WorldPointerTarget::{Hud, Panel, Scene};

        let mask = AlphaHitMask::from_alpha8(4, 1, &[255, 0, 255, 0], 128).unwrap();
        let atlas_region = UvRect {
            u0: 0.25,
            v0: 0.0,
            u1: 0.75,
            v1: 1.0,
        };
        let bounds = Rect::new(0.0, 0.0, 80.0, 80.0);
        for world in [false, true] {
            let mut tree = UiTree::new();
            let sprite = tree.spawn(
                NodeKind::Sprite {
                    texture: TextureId(1),
                    uv: atlas_region,
                    nine_slice: None,
                },
                NodeStyle::default(),
            );
            tree.set_bounds(sprite, bounds);
            tree.set_click_action(sprite, Some(ActionId(1)));
            let filter = AlphaMaskHitFilter::new(sprite, &mask).with_uv(|point| {
                map_sprite_local_to_uv(
                    point,
                    bounds,
                    atlas_region,
                    TextureFit::Fill,
                    [4.0, 1.0],
                    Default::default(),
                    false,
                )
            });
            let options = DispatchOptions {
                hit_filter: Some(&filter),
                ..Default::default()
            };
            let mapping = SurfaceMapping::new(
                [160.0; 2],
                Rect::new(0.0, 0.0, 160.0, 160.0),
                2.0,
                2.0,
                [0.0; 4],
            );
            let panels = [WorldUiPanel {
                id: (),
                quad: WorldUiQuad {
                    origin: [0.0; 3],
                    right: [1.0, 0.0, 0.0],
                    down: [0.0, -1.0, 0.0],
                    width_px: 80.0,
                    height_px: 80.0,
                    pixels_per_unit: 80.0,
                },
                cull: None,
            }];
            let mut router = WorldPointerRouter::new(PointerId::Mouse, 1);
            let sprite_target = if world { Panel(()) } else { Hud };
            for (x, expected) in [(20.0, Scene), (60.0, sprite_target)] {
                let ray = Ray3 {
                    origin: [(x - 40.0) / 80.0, 0.0, 1.0],
                    dir: [0.0, 0.0, -1.0],
                };
                for phase in [
                    PointerPhase::Down(PointerButton::Primary),
                    PointerPhase::Up(PointerButton::Primary),
                ] {
                    assert_eq!(
                        router.route(
                            phase,
                            [2.0 * x, 80.0],
                            ray,
                            None,
                            if world { &panels } else { &[] },
                            |target, event| match target {
                                Hud if !world =>
                                    tree.dispatch_mapped_surface_pointer(
                                        sprite, mapping, event, options
                                    )
                                    .consumed,
                                Panel(()) =>
                                    tree.dispatch_surface_pointer(sprite, event, options)
                                        .consumed,
                                _ => false,
                            }
                        ),
                        Some(expected),
                    );
                }
                let clicks = tree
                    .drain_actions()
                    .filter(|action| {
                        matches!(
                            action,
                            UiAction::Trigger {
                                action: ActionId(1),
                                ..
                            }
                        )
                    })
                    .count();
                assert_eq!(clicks, usize::from(expected == sprite_target));
            }
        }
    }
}
