use bitflags::bitflags;
use fret_render::Rect;
use smallvec::SmallVec;

use crate::{
    EventKind, NavDirection, NodeId, SeatId, UiTree,
    semantics::{Orientation, SemanticsRole},
};

use super::{
    FocusCause, FocusDirection, FocusStep, Interaction, NavNeighbors, NavTarget, RovingFocus,
};

bitflags! {
    /// Axes on which automatic spatial navigation is contained by a node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct NavTrap: u8 {
        const HORIZONTAL = 1 << 0;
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

#[derive(Debug)]
pub struct SpatialNav;

impl SpatialNav {
    /// Prefers overlapping rows or columns for cardinal moves and an angular sector for diagonals.
    pub fn score(from: Rect, to: Rect, direction: NavDirection) -> Option<(bool, f32)> {
        Self::score_with_band(
            from,
            Self::orthogonal_interval(from, direction),
            to,
            direction,
        )
    }

    fn orthogonal_interval(rect: Rect, direction: NavDirection) -> [f32; 2] {
        match direction {
            NavDirection::Left | NavDirection::Right => [rect.y, rect.y + rect.height],
            _ => [rect.x, rect.x + rect.width],
        }
    }

    fn score_with_band(
        from: Rect,
        [c, d]: [f32; 2],
        to: Rect,
        direction: NavDirection,
    ) -> Option<(bool, f32)> {
        let diagonal = match direction {
            NavDirection::UpLeft => Some([-1.0, -1.0]),
            NavDirection::UpRight => Some([1.0, -1.0]),
            NavDirection::DownLeft => Some([-1.0, 1.0]),
            NavDirection::DownRight => Some([1.0, 1.0]),
            _ => None,
        };
        if let Some([horizontal, vertical]) = diagonal {
            let dx = horizontal * (to.x + to.width * 0.5 - (from.x + from.width * 0.5));
            let dy = vertical * (to.y + to.height * 0.5 - (from.y + from.height * 0.5));
            let forward = dx + dy;
            let lateral = (dx - dy).abs();
            let score = forward * forward + 4.0 * lateral * lateral;
            return (forward > 0.0 && score.is_finite())
                .then_some((lateral > forward * (std::f32::consts::SQRT_2 - 1.0), score));
        }
        let project = |r: Rect| match direction {
            NavDirection::Right => (r.x, r.x + r.width),
            NavDirection::Left => (-r.x - r.width, -r.x),
            NavDirection::Down => (r.y, r.y + r.height),
            NavDirection::Up => (-r.y - r.height, -r.y),
            _ => unreachable!(),
        };
        let (a, b) = project(from);
        let (p, q) = project(to);
        let [r, s] = Self::orthogonal_interval(to, direction);
        if ![a, b, c, d, p, q, r, s].into_iter().all(f32::is_finite)
            || p.midpoint(q) <= a.midpoint(b)
        {
            return None;
        }
        let forward = (p - b).max(0.0);
        let lateral = c.midpoint(d) - r.midpoint(s);
        let score = forward * forward + lateral * lateral;
        score.is_finite().then_some((r >= d || c >= s, score))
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
        let Some(bounds) = self.visual_bounds(from) else {
            return false;
        };
        let next = self.nearest_focus(
            |id| {
                self.has_role(id, SemanticsRole::Option)
                    && self.is_within(id, popup)
                    && self.can_interact_for_seat(root, seat, id, Interaction::Focus)
            },
            |id| SpatialNav::score(bounds, self.spatial_bounds(id, from)?, direction),
        );
        self.navigate_to(root, seat, next)
    }

    pub(crate) fn spatial_focus(
        &mut self,
        root: NodeId,
        seat: SeatId,
        direction: NavDirection,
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
            let next = self.tab_candidate(scope, None, false, true, seat, &|id| {
                self.can_interact_for_seat(root, seat, id, Interaction::Focus)
            });
            return self.navigate_to(root, seat, next) || trap.is_some();
        };
        if self.interactive_viewport(from) {
            return false;
        }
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
                .filter(|&id| self.can_interact_for_seat(root, seat, id, Interaction::Focus))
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

        let from_bounds = self.visual_bounds(from).unwrap_or_default();
        let eligible = |id| self.can_interact_for_seat(root, seat, id, Interaction::Focus);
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
                band: SpatialNav::orthogonal_interval(from_bounds, direction),
            });
        let mut exhausted = radio_group;
        let mut next = None;
        let mut contained = trap.is_some();
        for group in self.ancestors(from) {
            let rules = self.focus.rules.get(&group);
            let edge = rules.is_some_and(|rules| rules.nav_trap.intersects(axis));
            let boundary = group == scope;
            let preferred = rules.is_some_and(|rules| rules.scope.is_some())
                || (group != from && self.styles.flags[group].scrolls());
            if boundary || edge || preferred {
                next = self.nearest_focus(
                    |id| {
                        id != from
                            && exhausted.is_none_or(|group| !self.is_within(id, group))
                            && self.is_within(id, group)
                            && eligible(id)
                            && self.forwarded_focus(id, &eligible) == id
                    },
                    |id| {
                        SpatialNav::score_with_band(
                            from_bounds,
                            manifold.band,
                            self.spatial_bounds(id, from)?,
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
        if self.navigate_to(root, seat, next) {
            self.focus.seats.get_mut(seat).manifold = Some(manifold);
            true
        } else {
            contained
        }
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
            let eligible = |id| self.can_interact_for_seat(root, seat, id, Interaction::Focus);
            let focus = self.forwarded_focus(target, &eligible);
            if focus != from
                && self.can_focus(focus)
                && eligible(focus)
                && self.spatial_bounds(focus, from).is_some()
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

    fn spatial_bounds(&self, node: NodeId, from: NodeId) -> Option<Rect> {
        let bounds = self.bounds(node)?.outset(
            self.styles
                .painted_border(node, self.layout.direction(node))
                .sanitized(),
            0.0,
        );
        self.visible_rect_except(node, bounds, |parent| {
            self.styles.flags[parent].scrolls() && self.is_within(from, parent)
        })
    }
}
