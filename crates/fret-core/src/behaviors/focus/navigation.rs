use bitflags::bitflags;
use fret_render::Rect;
use smallvec::SmallVec;

use crate::{
    EventKind, NavDirection, NodeId, OccupantId, SeatId, UiTree,
    semantics::{Orientation, SemanticsRole},
    spatial::TransformSpace,
};

use super::{
    FocusCause, FocusDirection, FocusStep, Interaction, NavNeighbors, NavTarget, RovingFocus,
};

bitflags! {
    /// Axes on which automatic spatial navigation is contained by a node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct NavTrap: u8 {
        /// Contains leftward and rightward navigation within the scope.
        const HORIZONTAL = 1 << 0;
        /// Contains upward and downward navigation within the scope.
        const VERTICAL = 1 << 1;
    }
}

impl NavTrap {
    fn axis(direction: NavDirection) -> Self {
        match direction {
            NavDirection::Left | NavDirection::Right => Self::HORIZONTAL,
            NavDirection::Up | NavDirection::Down => Self::VERTICAL,
            _ => Self::all(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NavManifold {
    pub scope: NodeId,
    axis: NavTrap,
    // Rebinding a row can move its retained node to a different column.
    band: [f32; 2],
}

impl NavNeighbors {
    fn target(&self, direction: NavDirection) -> &NavTarget {
        match direction {
            NavDirection::Up => &self.up,
            NavDirection::Down => &self.down,
            NavDirection::Left => &self.left,
            NavDirection::Right => &self.right,
            NavDirection::UpLeft => &self.up_left,
            NavDirection::UpRight => &self.up_right,
            NavDirection::DownLeft => &self.down_left,
            NavDirection::DownRight => &self.down_right,
        }
    }
}

/// One outward directional step owned by the current seat, focus and opening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavContinuation {
    /// Generation of the owning overlay opening, when focus is inside one.
    pub opening_generation: Option<u64>,
    /// Seat focus revision when the step was deferred.
    pub focus_revision: u64,
    /// Generation-stamped focus target that initiated the step.
    pub occupant: OccupantId,
    /// Direction to resume after layout.
    pub direction: NavDirection,
    boundary: OccupantId,
}

/// Geometry scoring for automatic directional focus navigation.
#[derive(Debug)]
pub struct SpatialNav;

type Point = [f32; 2];
type NavPolygon = SmallVec<[Point; 8]>;

fn corners(rect: Rect) -> [Point; 4] {
    [
        [rect.x, rect.y],
        [rect.x + rect.width, rect.y],
        [rect.x + rect.width, rect.y + rect.height],
        [rect.x, rect.y + rect.height],
    ]
}

fn difference(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}
fn dot(a: Point, b: Point) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn cross(a: Point, b: Point) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

fn edges(polygon: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    polygon
        .iter()
        .copied()
        .zip(polygon.iter().copied().cycle().skip(1))
}

fn distance_to_edge(point: Point, a: Point, b: Point) -> f32 {
    let offset = difference(point, a);
    let edge = difference(b, a);
    let length = dot(edge, edge);
    let t = if length > 0.0 {
        (dot(offset, edge) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let distance = [offset[0] - edge[0] * t, offset[1] - edge[1] * t];
    dot(distance, distance)
}

fn edge_distance(from: &[Point], to: &[Point]) -> f32 {
    let mut distance = f32::INFINITY;
    for (a, b) in edges(from) {
        for (c, d) in edges(to) {
            let ab = difference(b, a);
            let cd = difference(d, c);
            let span = cross(ab, cd);
            if span != 0.0 {
                let offset = difference(c, a);
                let t = cross(offset, cd) / span;
                let u = cross(offset, ab) / span;
                if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                    return 0.0;
                }
            }
            distance = distance
                .min(distance_to_edge(a, c, d))
                .min(distance_to_edge(b, c, d))
                .min(distance_to_edge(c, a, b))
                .min(distance_to_edge(d, a, b));
        }
    }
    distance
}

fn clip_polygon(mut polygon: NavPolygon, clip: Rect) -> NavPolygon {
    let mut clipped = NavPolygon::new();
    for (axis, limit, side) in [
        (0, clip.x, 1.0),
        (0, clip.x + clip.width, -1.0),
        (1, clip.y, 1.0),
        (1, clip.y + clip.height, -1.0),
    ] {
        clipped.clear();
        for (from, to) in edges(&polygon) {
            let start = (from[axis] - limit) * side;
            let end = (to[axis] - limit) * side;
            if start >= 0.0 {
                clipped.push(from);
            }
            if (start < 0.0) != (end < 0.0) {
                let t = start / (start - end);
                clipped.push(std::array::from_fn(|axis| {
                    from[axis] + t * (to[axis] - from[axis])
                }));
            }
        }
        std::mem::swap(&mut polygon, &mut clipped);
    }
    polygon
}

fn project_polygon(space: TransformSpace, bounds: Rect) -> NavPolygon {
    let corners = corners(bounds);
    if let Some(affine) = space.affine() {
        return corners
            .into_iter()
            .map(|point| affine.point(point))
            .collect();
    }
    let [x, y, offset] = space.homography().0.map(|column| column.map(f64::from));
    let homogeneous = corners.map(|[u, v]| {
        std::array::from_fn(|i| x[i] * f64::from(u) + y[i] * f64::from(v) + offset[i])
    });
    let mut polygon = NavPolygon::new();
    // Match Homography2d's visible half-space before the perspective divide.
    let near = f64::from(1e-4_f32);
    let mut project = |[x, y, w]: [f64; 3]| polygon.push([(x / w) as f32, (y / w) as f32]);
    for (index, a) in homogeneous.into_iter().enumerate() {
        let b = homogeneous[(index + 1) % homogeneous.len()];
        if a[2] > near {
            project(a);
        }
        if (a[2] > near) != (b[2] > near) {
            let weight_a = (b[2] - near) / (b[2] - a[2]);
            project([
                a[0] * weight_a + b[0] * (1.0 - weight_a),
                a[1] * weight_a + b[1] * (1.0 - weight_a),
                near,
            ]);
        }
    }
    polygon
}

impl SpatialNav {
    /// Prefers the directional beam and then the distance between facing outlines.
    pub fn score(from: Rect, to: Rect, direction: NavDirection) -> Option<(bool, f32)> {
        let from = corners(from);
        let band = Self::band(&from, direction);
        Self::score_with_band(&from, band, &corners(to), direction)
    }

    fn direction(direction: NavDirection) -> Point {
        use NavDirection::*;
        const DIAGONAL: f32 = std::f32::consts::FRAC_1_SQRT_2;
        match direction {
            Right => [1.0, 0.0],
            Left => [-1.0, 0.0],
            Down => [0.0, 1.0],
            Up => [0.0, -1.0],
            UpLeft => [-DIAGONAL, -DIAGONAL],
            UpRight => [DIAGONAL, -DIAGONAL],
            DownLeft => [-DIAGONAL, DIAGONAL],
            DownRight => [DIAGONAL, DIAGONAL],
        }
    }

    fn transverse(direction: NavDirection) -> Point {
        let [x, y] = Self::direction(direction);
        if y == 0.0 {
            [0.0, 1.0]
        } else {
            [y.abs(), -x * y.signum()]
        }
    }

    fn interval(polygon: &[Point], axis: Point) -> [f32; 2] {
        polygon
            .iter()
            .fold([f32::INFINITY, f32::NEG_INFINITY], |[min, max], &point| {
                let value = dot(axis, point);
                [min.min(value), max.max(value)]
            })
    }

    fn band(polygon: &[Point], direction: NavDirection) -> [f32; 2] {
        Self::interval(polygon, Self::transverse(direction))
    }

    fn score_with_band(
        from: &[Point],
        band: [f32; 2],
        to: &[Point],
        direction: NavDirection,
    ) -> Option<(bool, f32)> {
        let axis = Self::direction(direction);
        let center = |points: &[Point]| {
            points
                .iter()
                .fold([0.0; 2], |[x, y], point| [x + point[0], y + point[1]])
                .map(|value| value / points.len() as f32)
        };
        let offset = difference(center(to), center(from));
        let forward = dot(offset, axis);
        if !forward.is_finite() || forward <= 0.0 {
            return None;
        }
        let [lo, hi] = Self::band(to, direction);
        let diagonal = NavTrap::axis(direction) == NavTrap::all();
        let lateral = if diagonal {
            dot(offset, Self::transverse(direction))
        } else {
            lo.midpoint(hi) - band[0].midpoint(band[1])
        };
        let outside = if diagonal {
            lateral.abs() > forward * (std::f32::consts::SQRT_2 - 1.0)
        } else {
            lo >= band[1] || band[0] >= hi
        };
        // The balloon expands from the actual outline. An inflated bounding box
        // would give an oblique candidate credit for empty space at its corners.
        let score = edge_distance(from, to) + if diagonal { 4.0 } else { 1.0 } * lateral * lateral;
        score.is_finite().then_some((outside, score))
    }
}

impl UiTree {
    /// Returns the nearest focus scope, or the routed root when the node has no focus scope.
    pub fn navigation_scope(&self, id: NodeId) -> NodeId {
        self.navigation_scope_before(id, None)
    }

    fn navigation_scope_before(&self, id: NodeId, boundary: Option<NodeId>) -> NodeId {
        let mut scope = id;
        for ancestor in self.ancestors(id) {
            scope = ancestor;
            if Some(ancestor) == boundary || self.focus_scope(ancestor).is_some() {
                break;
            }
        }
        scope
    }

    /// A directional link can reach a nested scope's root from its enclosing scope.
    pub fn is_in_navigation_scope(&self, id: NodeId, scope: NodeId) -> bool {
        if id == scope {
            return self.kind(id).is_some();
        }
        self.ancestors(id)
            .skip(1)
            .find(|&node| node == scope || self.focus_scope(node).is_some())
            == Some(scope)
    }

    pub(crate) fn focus_list_option(
        &mut self,
        root: NodeId,
        seat: SeatId,
        popup: NodeId,
        from: NodeId,
        direction: NavDirection,
    ) -> bool {
        let Some(shape) = self.navigation_shape(from, None) else {
            return false;
        };
        let next = self.nearest_focus(
            |id| {
                self.has_role(id, SemanticsRole::Option)
                    && self.is_within(id, popup)
                    && self.can_navigate_input_to(root, seat, id)
            },
            |id| {
                let candidate = self.navigation_shape(id, Some(from))?;
                SpatialNav::score_with_band(
                    &shape,
                    SpatialNav::band(&shape, direction),
                    &candidate,
                    direction,
                )
            },
        );
        self.navigate_to(root, seat, next)
    }

    pub(crate) fn spatial_focus(
        &mut self,
        root: NodeId,
        seat: SeatId,
        direction: NavDirection,
    ) -> bool {
        if self
            .nav_continuation(root, seat)
            .is_some_and(|pending| pending.direction == direction)
        {
            return true;
        }
        self.spatial_focus_outward(root, seat, direction, None)
    }

    fn spatial_focus_outward(
        &mut self,
        root: NodeId,
        seat: SeatId,
        direction: NavDirection,
        outward: Option<NodeId>,
    ) -> bool {
        let trap = self.focus_trap(root, seat);
        let current = self
            .focused_for_seat(seat)
            .filter(|&id| self.can_interact_for_seat(root, seat, id, Interaction::Focus));
        let scope = trap
            .or_else(|| {
                let layer = self.routed_root(current?);
                (self.layers.surface(layer) == Some(root)).then_some(layer)
            })
            .unwrap_or(root);
        let Some(from) = current else {
            if outward.is_some() {
                return false;
            }
            let next = self.tab_candidate(scope, None, false, true, seat, &|id| {
                self.can_navigate_input_to(root, seat, id)
            });
            return self.navigate_to(root, seat, next) || trap.is_some();
        };
        if self.interactive_viewport(from) {
            return false;
        }
        let Some(from_shape) = self.navigation_shape(from, None) else {
            return trap.is_some();
        };
        let mut exhausted = outward;
        if outward.is_none() {
            let namespace = self.navigation_scope_before(from, Some(scope));
            if let Some(consumed) = self.navigate_link(root, seat, from, namespace, direction) {
                return consumed;
            }
            let radio_group = self.route_parent(from).filter(|&group| {
                self.has_role(from, SemanticsRole::RadioButton)
                    && self.has_role(group, SemanticsRole::RadioGroup)
            });
            if let Some(group) = radio_group
                && let Some(step) = self.radio_focus_step(group, direction)
            {
                let enabled: SmallVec<[NodeId; 8]> = self
                    .radio_options(group)
                    .filter(|&id| self.can_navigate_input_to(root, seat, id))
                    .collect();
                if let Some(next) =
                    RovingFocus::step(&enabled, Some(from), step).filter(|&next| next != from)
                    && self.navigate_focus_for_seat(root, seat, next)
                {
                    let source = self.active_input_device_for_seat(seat).source();
                    let _ = self.trigger_for_seat(next, &EventKind::Click, source, seat);
                }
                return true;
            }
            exhausted = radio_group;
        }
        let eligible = |id| self.can_navigate_input_to(root, seat, id);
        let axis = NavTrap::axis(direction);
        let manifold = self
            .focus
            .seats
            .get(seat)
            .and_then(|focus| focus.manifold)
            .filter(|m| m.axis == axis && m.scope == scope)
            .unwrap_or_else(|| NavManifold {
                scope,
                axis,
                band: SpatialNav::band(&from_shape, direction),
            });
        let mut next = None;
        let mut contained = trap.is_some();
        let groups = self
            .ancestors(from)
            .take_while(|&group| group != scope)
            .chain(std::iter::once(scope));
        for group in groups {
            if outward.is_some_and(|owner| self.is_within(group, owner)) {
                if group == scope {
                    break;
                }
                continue;
            }
            let edge = self.focus_scope_policy(group).dir_nav.intersects(axis);
            let boundary = group == scope;
            let preferred = self.focus_scope(group).is_some()
                || (group != from && self.styles.flags[group].scrolls());
            if boundary || edge || preferred {
                next = self.nearest_focus(
                    |id| {
                        id != from
                            && exhausted.is_none_or(|group| !self.is_within(id, group))
                            && (if boundary {
                                self.scope_contains(group, id)
                            } else {
                                self.is_within(id, group)
                            })
                            && eligible(id)
                            && self.forwarded_focus(id, &eligible) == id
                    },
                    |id| {
                        SpatialNav::score_with_band(
                            &from_shape,
                            manifold.band,
                            &self.navigation_shape(id, Some(from))?,
                            direction,
                        )
                    },
                );
                if next.is_some() || boundary || edge {
                    contained |= edge;
                    break;
                }
                exhausted = Some(group);
            }
        }
        let next = next.map(|target| self.spatial_remembered(root, seat, from, target));
        if self.navigate_to(root, seat, next) {
            self.focus.seats.get_mut(seat).manifold = Some(manifold);
            true
        } else {
            contained && outward.is_none()
        }
    }

    fn spatial_remembered(
        &self,
        root: NodeId,
        seat: SeatId,
        from: NodeId,
        target: NodeId,
    ) -> NodeId {
        self.scopes(target)
            .take_while(|(scope, _)| !self.is_within(from, *scope))
            .filter(|(_, scope)| scope.remember_last)
            .filter_map(|(scope, _)| self.remembered_focus(scope, seat))
            .filter(|&node| {
                self.can_navigate_input_to(root, seat, node)
                    && self.can_focus(node)
                    && self.navigation_shape(node, Some(from)).is_some()
            })
            .last()
            .unwrap_or(target)
    }

    fn stamp_nav_continuation(
        &self,
        surface: NodeId,
        seat: SeatId,
        boundary: NodeId,
        direction: NavDirection,
    ) -> Option<NavContinuation> {
        let occupant = self.occupant_id(self.focused_for_seat(seat)?)?;
        (self.focus_surface(seat) == Some(surface)
            && self.is_within(occupant.node, boundary)
            && self.window_has_focus(surface)
            && self.can_navigate_input_to(surface, seat, occupant.node))
        .then_some(())?;
        Some(NavContinuation {
            opening_generation: self.layer_open_generation(self.routed_root(occupant.node)),
            focus_revision: self.focus_revision_for_seat(seat),
            occupant,
            direction,
            boundary: self.occupant_id(boundary)?,
        })
    }

    /// Schedules one outward step after this surface's next layout. Repeated requests
    /// with the same direction and live focus share the slot.
    #[must_use]
    pub fn defer_nav_continuation(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        boundary: NodeId,
        direction: NavDirection,
    ) -> bool {
        self.note_nav_direction(surface, seat, direction);
        if self.nav_continuation(surface, seat).is_some() {
            return true;
        }
        let Some(pending) = self.stamp_nav_continuation(surface, seat, boundary, direction) else {
            return false;
        };
        self.focus.continuations.insert((surface, seat), pending);
        true
    }

    /// Hands a grid boundary to spatial navigation. When layout is pending, the
    /// same one-shot step runs against the settled geometry.
    #[must_use]
    pub fn continue_nav_at_boundary(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        boundary: NodeId,
        direction: NavDirection,
    ) -> bool {
        if !self.defer_nav_continuation(surface, seat, boundary, direction) {
            return false;
        }
        if !self.has_settled_surface_layout(surface) {
            return true;
        }
        self.resume_nav_continuation(surface, seat)
    }

    /// Returns a deferred directional step if its focus and scope are still current.
    pub fn nav_continuation(&self, surface: NodeId, seat: SeatId) -> Option<NavContinuation> {
        let pending = *self.focus.continuations.get(&(surface, seat))?;
        (self.stamp_nav_continuation(surface, seat, pending.boundary.node, pending.direction)
            == Some(pending))
        .then_some(pending)
    }

    /// Drops a pending step for this surface and seat. Returns whether one was queued.
    pub fn cancel_nav_continuation(&mut self, surface: NodeId, seat: SeatId) -> bool {
        self.focus.continuations.remove(&(surface, seat)).is_some()
    }

    pub(crate) fn note_nav_direction(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        direction: NavDirection,
    ) {
        if self
            .focus
            .continuations
            .get(&(surface, seat))
            .is_some_and(|pending| pending.direction != direction)
        {
            self.cancel_nav_continuation(surface, seat);
        }
    }

    pub(crate) fn cancel_nav_continuations_in(&mut self, root: NodeId) {
        if self.focus.continuations.is_empty() {
            return;
        }
        let mut pending = std::mem::take(&mut self.focus.continuations);
        pending.retain(|&(surface, _), request| {
            surface != root
                && !self.is_within(request.occupant.node, root)
                && !self.is_within(request.boundary.node, root)
        });
        self.focus.continuations = pending;
    }

    pub(crate) fn settle_nav_continuations(&mut self, surface: Option<NodeId>) {
        let keys: SmallVec<[_; 2]> = self
            .focus
            .continuations
            .keys()
            .copied()
            .filter(|&(root, _)| {
                surface.is_none_or(|surface| surface == self.layout_surface_root(root))
                    && self.has_settled_surface_layout(root)
            })
            .collect();
        for (root, seat) in keys {
            let _ = self.resume_nav_continuation(root, seat);
        }
    }

    fn resume_nav_continuation(&mut self, surface: NodeId, seat: SeatId) -> bool {
        let pending = self.nav_continuation(surface, seat);
        self.cancel_nav_continuation(surface, seat);
        pending.is_some_and(|pending| {
            self.spatial_focus_outward(
                surface,
                seat,
                pending.direction,
                Some(pending.boundary.node),
            )
        })
    }

    fn radio_focus_step(&self, group: NodeId, direction: NavDirection) -> Option<FocusStep> {
        let orientation = self.authored_semantics(group)?.orientation;
        let backwards = match (orientation, direction) {
            (Some(Orientation::Horizontal), NavDirection::Left | NavDirection::Right) => {
                (direction == NavDirection::Left) != self.layout.direction(group).is_rtl()
            }
            (None | Some(Orientation::Vertical), NavDirection::Up | NavDirection::Down) => {
                direction == NavDirection::Up
            }
            _ => return None,
        };
        Some(FocusStep {
            direction: if backwards {
                FocusDirection::Backward
            } else {
                FocusDirection::Forward
            },
            wrap: true,
        })
    }

    fn navigate_link(
        &mut self,
        root: NodeId,
        seat: SeatId,
        from: NodeId,
        scope: NodeId,
        direction: NavDirection,
    ) -> Option<bool> {
        let mut cursor = from;
        let mut visited: SmallVec<[NodeId; 5]> = smallvec::smallvec![from];
        for _ in 0..4 {
            let links = self.focus.rules.get(&cursor)?.neighbors.as_ref()?;
            let link = links.target(direction);
            if *link == NavTarget::Block {
                return Some(true);
            }
            let block_unavailable = matches!(link, NavTarget::NodeOrBlock(_));
            let Some(target) = self
                .resolve_nav_target(scope, cursor, link, true)
                .filter(|id| !visited.contains(id))
            else {
                return block_unavailable.then_some(true);
            };
            let eligible = |id| self.can_navigate_input_to(root, seat, id);
            let focus = self.forwarded_focus(target, &eligible);
            if focus != from
                && self.can_focus(focus)
                && eligible(focus)
                && self.navigation_shape(focus, Some(from)).is_some()
            {
                return Some(self.navigate_focus_for_seat(root, seat, focus));
            }
            if block_unavailable {
                return Some(true);
            }
            cursor = target;
            visited.push(target);
        }
        None
    }

    fn resolve_nav_target(
        &self,
        scope: NodeId,
        from: NodeId,
        target: &NavTarget,
        scope_local: bool,
    ) -> Option<NodeId> {
        let in_scope = |id| {
            id != from
                && if scope_local {
                    self.is_in_navigation_scope(id, scope)
                } else {
                    self.is_within(id, scope)
                }
        };
        if let NavTarget::Node(id) | NavTarget::NodeOrBlock(id) = *target {
            return (self.kind(id).is_some() && in_scope(id)).then_some(id);
        }
        let matches = |id| match target {
            NavTarget::Key(key) => self.key(id) == Some(key),
            NavTarget::Action(action) => self.event_action(id, &EventKind::Click) == Some(*action),
            _ => false,
        };
        if matches!(target, NavTarget::Auto | NavTarget::Block) {
            return None;
        }
        self.focus
            .candidates
            .iter()
            .copied()
            .chain(
                self.focus
                    .rules
                    .iter()
                    .filter_map(|(&id, rules)| rules.forward.is_some().then_some(id)),
            )
            .filter(|&id| matches(id) && in_scope(id))
            .min()
    }

    pub(super) fn forwarded_focus(
        &self,
        from: NodeId,
        eligible: &impl Fn(NodeId) -> bool,
    ) -> NodeId {
        self.forwarded_focus_for(from, FocusCause::Navigated, eligible)
    }

    pub(super) fn forwarded_focus_for(
        &self,
        from: NodeId,
        cause: FocusCause,
        eligible: &impl Fn(NodeId) -> bool,
    ) -> NodeId {
        let mut focus = from;
        let mut cursor = from;
        while let Some(target) = self
            .focus
            .rules
            .get(&cursor)
            .and_then(|rules| rules.forward.as_ref())
            .and_then(|link| self.resolve_nav_target(cursor, cursor, link, false))
            .filter(|&target| eligible(target))
        {
            if self.accepts_focus_cause(target, cause) {
                focus = target;
            }
            cursor = target;
        }
        focus
    }

    fn navigation_shape(&self, node: NodeId, viewer: Option<NodeId>) -> Option<NavPolygon> {
        let bounds = self.bounds(node)?;
        let shape = if viewer.is_some() {
            bounds.outset(
                self.styles
                    .painted_border(node, self.layout.direction(node))
                    .sanitized(),
                0.0,
            )
        } else {
            bounds
        };
        let mut polygon = project_polygon(self.node_to_surface(node)?, shape);
        if polygon.len() < 3 || !polygon.iter().flatten().all(|value| value.is_finite()) {
            return None;
        }
        if let Some(from) = viewer {
            let clip = self.clip_in_surface_except(node, |parent| {
                self.styles.flags[parent].scrolls() && self.is_within(from, parent)
            })?;
            polygon = clip_polygon(polygon, clip);
        }
        (polygon.len() >= 3).then_some(polygon)
    }
}
