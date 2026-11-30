use crate::{
    NodeId, PointerEvents, PseudoState, UiTree,
    behaviors::LayerKind,
    layout::Display,
    semantics::SemanticsFlags,
    tree::{accessors, records},
};
use fret_render::{Affine2d, Rect};
use smallvec::SmallVec;

/// Refines a node's shape in coordinates relative to its untransformed top-left corner.
pub type HitFilter<'a> = dyn Fn(NodeId, [f32; 2]) -> bool + 'a;

records! {
    #[derive(Clone, PartialEq, Copy)]
    /// 3D picking ray in world space.
    pub struct Ray3 { pub origin: [f32; 3], pub dir: [f32; 3] }

    #[derive(Clone, PartialEq, Copy)]
    /// Finite 3D world-space UI quad used for diegetic raycast hit-testing.
    pub struct WorldUiQuad {
        pub origin: [f32; 3], pub right: [f32; 3], pub down: [f32; 3],
        pub width_px: f32, pub height_px: f32, pub pixels_per_unit: f32,
    }
    #[derive(Clone, PartialEq, Copy)]
    pub struct WorldUiHit {
        pub x: f32, pub y: f32,
        /// Ray parameter `t`. With a unit ray direction this is a world-space distance.
        pub distance: f32,
        pub front_facing: bool,
    }
}

/// Projects a ray onto the centered UI plane using the quad's right/down basis.
pub fn ray_plane_to_ui_point(ray: Ray3, quad: WorldUiQuad) -> Option<WorldUiHit> {
    let WorldUiQuad {
        origin,
        right,
        down,
        width_px,
        height_px,
        pixels_per_unit,
    } = quad;
    if ![width_px, height_px, pixels_per_unit]
        .into_iter()
        .all(|x| x.is_finite() && x > 0.0)
    {
        return None;
    }
    let normal = cross(right, down);
    let normal_sq = dot(normal, normal);
    let denom = dot(ray.dir, normal);
    let epsilon = 1e-6 * normal_sq.sqrt() * dot(ray.dir, ray.dir).sqrt();
    if !denom.is_finite() || denom.abs() <= epsilon {
        return None;
    }
    let offset = std::array::from_fn(|i| ray.origin[i] - origin[i]);
    let distance = -dot(offset, normal) / denom;
    if !distance.is_finite() || distance < 0.0 {
        return None;
    }
    let local = std::array::from_fn(|i| offset[i] + ray.dir[i] * distance);
    let project = |axis, extent| dot(axis, normal) * (pixels_per_unit / normal_sq) + extent * 0.5;
    let x = project(cross(local, down), width_px);
    let y = project(cross(right, local), height_px);
    ((0.0..=width_px).contains(&x) && (0.0..=height_px).contains(&y)).then_some(WorldUiHit {
        x,
        y,
        distance,
        front_facing: denom > 0.0,
    })
}

accessors! {
    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] = std::array::from_fn(|i| {
        let (j, k) = ((i + 1) % 3, (i + 2) % 3);
        a[j] * b[k] - a[k] * b[j]
    });
}

impl UiTree {
    pub(super) fn submenu_hover(
        &self,
        root: NodeId,
        from: [f32; 2],
        point: [f32; 2],
        hit: Option<NodeId>,
    ) -> Option<NodeId> {
        let layer = self.top_interactive_overlay(root)?;
        let anchor = layer.anchor.filter(|_| layer.parent_layer.is_some())?;
        if hit.is_some_and(|hit| self.is_within(hit, layer.root)) {
            return None;
        }
        let anchor_bounds = self.visual_bounds(anchor)?;
        let menu = self.visual_bounds(layer.root)?;
        let [x, y] = self.center(anchor);
        let [mx, my] = self.center(layer.root);
        let (edge, axis, a, b) = if (mx - x).abs() >= (my - y).abs() {
            let edge = if mx >= x { menu.x } else { menu.x + menu.width };
            (edge, 0, [edge, menu.y], [edge, menu.y + menu.height])
        } else {
            let edge = if my >= y {
                menu.y
            } else {
                menu.y + menu.height
            };
            (edge, 1, [menu.x, edge], [menu.x + menu.width, edge])
        };
        let apex = [x, y];
        if menu.width <= 0.0
            || menu.height <= 0.0
            || edge == apex[axis]
            || (point[axis] - edge).abs() >= (from[axis] - edge).abs()
        {
            return None;
        }
        let inside = |[px, py]: [f32; 2]| {
            let cross =
                |[x, y]: [f32; 2], [ax, ay]: [f32; 2]| (ax - x) * (py - y) - (ay - y) * (px - x);
            let edges = [cross(apex, a), cross(a, b), cross(b, apex)];
            edges.iter().all(|&v| v >= 0.0) || edges.iter().all(|&v| v <= 0.0)
        };
        ((anchor_bounds.contains(from[0], from[1]) || inside(from)) && inside(point))
            .then_some(anchor)
    }

    accessors! {
        /// Hit-tests the tree and its layers in reverse paint order.
        pub fn hit_test(&self, root: NodeId, x: f32, y: f32) -> Option<NodeId> = self.hit_test_with(root, [x, y], None);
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
    ) -> (Option<NodeId>, bool) {
        if !point.into_iter().all(f32::is_finite)
            || (!INSPECT && !self.is_available(root))
            || (INSPECT && self.has_presentation_flag(root, SemanticsFlags::HIDDEN))
        {
            return (None, false);
        }
        let hit = |id| self.hit_branch::<INSPECT>(id, point, self.world_affine(id)?, filter);
        let mut shield = None;
        for layer in self.surface_layers(root).rev() {
            if !INSPECT
                && (layer.kind == LayerKind::Tooltip
                    || self
                        .interaction_flags(layer.root)
                        .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
                    || shield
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
            if let Some(target) = hit(layer.root) {
                return (Some(target), !INSPECT && layer.kind.traps_focus());
            }
            if !INSPECT && layer.kind.traps_focus() {
                shield = self.layers().menu_group(layer.root);
                if shield.is_none() {
                    return (None, true);
                }
            }
        }
        if shield.is_some() {
            return (None, true);
        }
        (hit(root), false)
    }
    fn hit_branch<const INSPECT: bool>(
        &self,
        root: NodeId,
        point: [f32; 2],
        world: Affine2d,
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        enum Visit {
            Branch(NodeId, Affine2d),
            Sibling(NodeId, usize, Affine2d),
            Target(NodeId, [f32; 2], Rect),
        }
        let mut pending = SmallVec::<[Visit; 32]>::new();
        let mut siblings = SmallVec::<[(NodeId, usize); 16]>::new();
        pending.push(Visit::Branch(root, world));
        while let Some(visit) = pending.pop() {
            let (id, world) = match visit {
                Visit::Branch(id, world) => (id, world),
                Visit::Sibling(parent, end, space) => {
                    let Some(index) = end.checked_sub(1) else {
                        continue;
                    };
                    pending.push(Visit::Sibling(parent, index, space));
                    let child = self.children(parent)[index];
                    if !self.layers().is_layer_root(child)
                        && let Some(local) = self.parent_affine(child, Some(parent))
                    {
                        pending.push(Visit::Branch(child, space.compose(local)));
                    }
                    continue;
                }
                Visit::Target(id, local, bounds) => {
                    if self.hit_target::<INSPECT>(id, local, bounds, filter) {
                        return Some(id);
                    }
                    continue;
                }
            };
            let Some(style) = self.styles.flags.get(id) else {
                continue;
            };
            let flags = self
                .authored_semantics(id)
                .map_or(SemanticsFlags::empty(), |node| node.flags);
            if style.display == Display::None
                || flags.contains(SemanticsFlags::HIDDEN)
                || if INSPECT {
                    flags.contains(SemanticsFlags::DEBUG_OVERLAY)
                } else {
                    style.pointer_events == PointerEvents::None
                        || self.pseudo_state(id).contains(PseudoState::EXITING)
                }
            {
                continue;
            }
            let Some(inverse) = world.inverse(1e-6) else {
                continue;
            };
            let local = inverse.point(point);
            let box_rect = self.local_bounds(id).unwrap_or_default();
            let bounds = Rect::new(0.0, 0.0, box_rect.width, box_rect.height);
            if INSPECT || style.pointer_events == PointerEvents::Auto {
                pending.push(Visit::Target(id, local, bounds));
            }
            if self.child_clip_shape(id, bounds).is_some_and(|shape| {
                let bounds = shape.bounds;
                bounds.width <= 0.0
                    || bounds.height <= 0.0
                    || !bounds.contains(local[0], local[1])
                    || !rounded_hit(
                        shape.corners,
                        [bounds.width, bounds.height],
                        [local[0] - bounds.x, local[1] - bounds.y],
                    )
            }) {
                continue;
            }
            let space = self.child_space(id, world);
            if self.has_non_zero_z(id) {
                siblings.clear();
                siblings.extend(
                    self.inline_children(id)
                        .enumerate()
                        .map(|(index, id)| (id, index)),
                );
                siblings
                    .sort_unstable_by_key(|&(id, index)| (self.styles.flags[id].z_index, index));
                pending.extend(siblings.iter().filter_map(|&(child, _)| {
                    let local = self.parent_affine(child, Some(id))?;
                    Some(Visit::Branch(child, space.compose(local)))
                }));
            } else if !self.children(id).is_empty() {
                pending.push(Visit::Sibling(id, self.children(id).len(), space));
            }
        }
        None
    }

    fn hit_target<const INSPECT: bool>(
        &self,
        id: NodeId,
        local: [f32; 2],
        bounds: Rect,
        filter: Option<&HitFilter<'_>>,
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
        hit && filter.is_none_or(|filter| filter(id, local))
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
