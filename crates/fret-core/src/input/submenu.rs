//! Pointer intent for anchored layers.

use fret_render::Rect;

use super::{HitFilter, HoverKey, InputDeviceId, PointerId, PointerPosition};
use crate::{
    ChangeSource, NodeId, UiTree,
    behaviors::{Interaction, Layer, LayerKind, PlacementSide},
};

use crate::behaviors::wake::OneShotDeadline;
use std::time::Duration;

const EDGE_PADDING: f32 = 8.0;
const BRIDGE_TOLERANCE: f32 = 4.0;
const JITTER: f32 = 1.0;
const BACKTRACK: f32 = 4.0;
const STALL: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy)]
/// Pointer intent toward the near edge of an anchored overlay.
pub struct SafeCorridor {
    apex: [f32; 2],
    last_motion: [f32; 2],
    best_progress: f32,
    remaining: f32,
    stall: f32,
}

#[derive(Debug, Clone, Copy)]
struct Bridge {
    axis: usize,
    direction: f32,
    start: f32,
    end: f32,
    from: [f32; 2],
    to: [f32; 2],
}

impl Bridge {
    fn between(anchor: Rect, popup: Rect, side: PlacementSide) -> Self {
        let axis = usize::from(matches!(side, PlacementSide::Above | PlacementSide::Below));
        let direction = if matches!(side, PlacementSide::Left | PlacementSide::Above) {
            -1.0
        } else {
            1.0
        };
        let axes = |rect: Rect| {
            [
                [rect.x, rect.x + rect.width],
                [rect.y, rect.y + rect.height],
            ]
        };
        let a = axes(anchor);
        let p = axes(popup);
        let start = if direction > 0.0 {
            a[axis][1]
        } else {
            a[axis][0]
        };
        let end = if direction > 0.0 {
            p[axis][0]
        } else {
            p[axis][1]
        };
        Self {
            axis,
            direction,
            start,
            end,
            from: a[1 - axis],
            to: p[1 - axis],
        }
    }

    fn contains(self, point: [f32; 2]) -> bool {
        let gap = (self.end - self.start) * self.direction;
        let distance = (point[self.axis] - self.start) * self.direction;
        let cross = point[1 - self.axis];
        if gap <= BRIDGE_TOLERANCE {
            // The trough connects the facing edges even when they touch or overlap slightly.
            return gap >= -BRIDGE_TOLERANCE
                && (gap.min(0.0) - BRIDGE_TOLERANCE..=gap.max(0.0) + BRIDGE_TOLERANCE)
                    .contains(&distance)
                && (self.from[0].min(self.to[0])..=self.from[1].max(self.to[1])).contains(&cross);
        }
        let progress = distance / gap;
        let [low, high] =
            std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * progress);
        (0.0..=1.0).contains(&progress) && (low..=high).contains(&cross)
    }
}

impl SafeCorridor {
    /// Starts at a surface-local pointer position with a 300-millisecond stall deadline.
    pub fn new(apex: [f32; 2]) -> Self {
        Self::with_stall(apex, STALL)
    }

    /// Starts at a surface-local pointer position with an explicit stall timeout.
    pub fn with_stall(apex: [f32; 2], stall: Duration) -> Self {
        let stall = stall.as_secs_f32();
        Self {
            apex,
            last_motion: apex,
            best_progress: 0.0,
            remaining: stall,
            stall,
        }
    }

    /// Reports whether the stall deadline is still open.
    pub fn is_active(self) -> bool {
        self.remaining > 0.0
    }
    /// Returns time remaining before the corridor expires, in seconds.
    pub fn remaining_seconds(self) -> f32 {
        self.remaining
    }

    /// Shared four-sided bridge between anchor and popup, including a flush-edge trough.
    pub fn rect_poly_contains(
        anchor: Rect,
        popup: Rect,
        side: PlacementSide,
        point: [f32; 2],
    ) -> bool {
        popup.contains(point[0], point[1]) || Bridge::between(anchor, popup, side).contains(point)
    }

    /// Tests one surface-local pointer segment against the corridor toward `bounds`.
    /// Infers the side when absent and renews the stall timeout on new forward progress.
    pub fn advance(
        &mut self,
        bounds: Rect,
        side: Option<PlacementSide>,
        from: [f32; 2],
        point: [f32; 2],
    ) -> bool {
        self.advance_from_anchor(None, bounds, side, from, point)
    }

    fn advance_from_anchor(
        &mut self,
        anchor: Option<Rect>,
        bounds: Rect,
        side: Option<PlacementSide>,
        from: [f32; 2],
        point: [f32; 2],
    ) -> bool {
        if !self.is_active() || bounds.width <= 0.0 || bounds.height <= 0.0 {
            return false;
        }
        let side = side.unwrap_or_else(|| {
            let x = bounds.x + bounds.width * 0.5 - self.apex[0];
            let y = bounds.y + bounds.height * 0.5 - self.apex[1];
            if x.abs() > y.abs() {
                if x > 0.0 {
                    PlacementSide::Right
                } else {
                    PlacementSide::Left
                }
            } else if y > 0.0 {
                PlacementSide::Below
            } else {
                PlacementSide::Above
            }
        });
        let apex = Rect::new(self.apex[0], self.apex[1], 0.0, 0.0);
        let mut bridge = Bridge::between(apex, bounds, side);
        let axis = bridge.axis;
        let cross = 1 - axis;
        let gap = (bridge.end - bridge.start) * bridge.direction;
        if gap < -BRIDGE_TOLERANCE {
            return false;
        }
        let progress = (point[axis] - bridge.start) * bridge.direction;
        let previous = (from[axis] - bridge.start) * bridge.direction;
        bridge.to[0] -= EDGE_PADDING;
        bridge.to[1] += EDGE_PADDING;
        let in_trough = gap <= BRIDGE_TOLERANCE && bridge.contains(point)
            || anchor.is_some_and(|anchor| Bridge::between(anchor, bounds, side).contains(point));
        let in_triangle = gap > BRIDGE_TOLERANCE && bridge.contains(point);
        if progress < 0.0
            || !(in_trough || in_triangle)
            || progress + BACKTRACK < previous
            || progress + BACKTRACK < self.best_progress
        {
            return false;
        }
        // A curved trajectory may wander laterally or briefly backtrack. Renew only
        // when it makes new progress, so tremor cannot hold a submenu open forever.
        let lateral_distance = |point: [f32; 2]| {
            (bridge.to[0] - point[cross])
                .max(0.0)
                .max(point[cross] - bridge.to[1])
        };
        let meaningful = progress > self.best_progress + JITTER
            || gap <= BRIDGE_TOLERANCE
                && lateral_distance(point) + JITTER < lateral_distance(self.last_motion);
        if meaningful {
            self.last_motion = point;
            self.best_progress = self.best_progress.max(progress);
            self.remaining = self.stall;
        }
        true
    }

    /// Advances a standalone corridor using caller-supplied elapsed seconds.
    pub fn tick(&mut self, dt: f32) {
        if dt.is_finite() && dt > 0.0 {
            self.remaining = (self.remaining - dt).max(0.0);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HoverCorridor {
    layer: NodeId,
    geometry: SafeCorridor,
    raw_hit: Option<NodeId>,
    deadline: OneShotDeadline,
}

impl UiTree {
    /// Returns the last tracked position of a physical hover contact on this surface.
    pub fn pointer_position_in_for_device(
        &self,
        surface: NodeId,
        device: InputDeviceId,
        id: PointerId,
    ) -> Option<[f32; 2]> {
        self.pointer_point_for(HoverKey {
            root: surface,
            device,
            id,
        })
    }

    /// Enumerates physical contacts with a tracked hover position on the surface.
    pub fn pointer_contacts_in(
        &self,
        surface: NodeId,
    ) -> impl Iterator<Item = (InputDeviceId, PointerId)> + '_ {
        self.input
            .pointer_positions
            .iter()
            .filter_map(move |position| {
                (position.root == surface).then_some((position.device, position.id))
            })
    }

    /// Sets the stall deadline for subsequently entered safe corridors.
    pub fn set_safe_corridor_stall(&mut self, stall: Duration) {
        self.input.safe_corridor_stall = Some(stall);
    }

    fn corridor_layers(
        &self,
        surface: NodeId,
        point: [f32; 2],
    ) -> impl Iterator<Item = Layer> + '_ {
        let top = self.interactive_layers(surface).rfind(|layer| {
            layer.kind != LayerKind::Persistent && self.layer_applies_at(layer.root, point)
        });
        let group = top.and_then(|layer| self.layers.menu_group(layer.root));
        std::iter::successors(top, move |layer| {
            let group = group?;
            let parent = self.layers.layer(layer.parent_layer?)?;
            (self.layers.menu_group(parent.root) == Some(group)
                && self.layer_surface(parent.root) == Some(surface)
                && self.eligibility(parent.root).is_interaction_branch())
            .then_some(parent)
        })
        .filter(|layer| layer.occlude && (layer.safe_corridor || layer.parent_layer.is_some()))
    }

    pub(super) fn is_corridor_menu_anchor(&self, key: HoverKey, anchor: NodeId) -> bool {
        self.input.pointer_positions.iter().any(|position| {
            position.key() == key
                && position.corridor.is_some_and(|hover| {
                    hover.geometry.is_active() && self.layers.is_menu_anchor(hover.layer, anchor)
                })
        }) && self.can_interact_for_seat(
            key.root,
            self.pointer_device_seat(key.device),
            anchor,
            Interaction::Activate,
        )
    }

    fn corridor_target(
        &self,
        layer: Layer,
        hit: Option<NodeId>,
    ) -> Option<(NodeId, Rect, Option<PlacementSide>)> {
        let anchor = self.geometric_anchor(layer.root).or_else(|| {
            layer
                .anchor
                .filter(|_| !self.layers.is_positioned(layer.root))
        })?;
        if hit.is_some_and(|hit| self.is_within(hit, layer.root) || self.is_within(hit, anchor)) {
            return None;
        }
        let bounds = self.visible_rect(layer.root, self.bounds(layer.root)?)?;
        let side = self.layer_placement(layer.root).map(|placed| placed.side);
        Some((anchor, bounds, side))
    }

    pub(super) fn safe_corridor_hover(
        &mut self,
        key: HoverKey,
        from: Option<[f32; 2]>,
        point: [f32; 2],
        hit: Option<NodeId>,
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        let index = self
            .input
            .pointer_positions
            .iter()
            .position(|p| p.key() == key)?;
        let position = self.input.pointer_positions[index];
        self.input.pointer_positions[index].corridor = None;
        let from = from?;
        let clock = self.input_clock();
        let stall = self.input.safe_corridor_stall.unwrap_or(STALL);
        let (anchor, layer, geometry, deadline) =
            self.corridor_layers(key.root, point).find_map(|layer| {
                let (anchor, bounds, side) = self.corridor_target(layer, hit)?;
                let retained = position.corridor.filter(|hover| {
                    hover.layer == layer.root
                        && hover.geometry.is_active()
                        && !hover.deadline.is_due(clock)
                });
                let mut geometry = retained.map(|hover| hover.geometry).or_else(|| {
                    let over_anchor = if let Some(filter) = filter {
                        self.input
                            .hovers
                            .iter()
                            .any(|(pointer, path)| *pointer == key && path.contains(&anchor))
                            || self
                                .menu_bar_hit_test_for(key, layer.root, from, Some(filter))
                                .is_some_and(|hit| self.is_within(hit, anchor))
                    } else {
                        self.visible_anchor_bounds(key.root, anchor)
                            .is_some_and(|bounds| bounds.contains(from[0], from[1]))
                    };
                    over_anchor.then(|| SafeCorridor::with_stall(from, stall))
                })?;
                let before = geometry.last_motion;
                let anchor_bounds = self.visible_anchor_bounds(key.root, anchor);
                if !geometry.advance_from_anchor(anchor_bounds, bounds, side, from, point) {
                    return None;
                }
                let deadline = retained
                    .filter(|_| before == geometry.last_motion)
                    .map_or_else(
                        || OneShotDeadline::after(clock, stall),
                        |hover| hover.deadline,
                    );
                Some((anchor, layer.root, geometry, deadline))
            })?;
        self.input.pointer_positions[index].corridor = Some(HoverCorridor {
            layer,
            geometry,
            raw_hit: hit,
            deadline,
        });
        Some(anchor)
    }

    pub(super) fn menu_corridor_gap_at(
        &self,
        key: HoverKey,
        point: [f32; 2],
        shield: NodeId,
    ) -> Option<(NodeId, NodeId)> {
        let group = self.layers.menu_group(shield)?;
        let position = *self
            .input
            .pointer_positions
            .iter()
            .find(|position| position.key() == key)?;
        let mut hover = position.corridor?;
        if self.layers.menu_group(hover.layer) != Some(group)
            || hover.deadline.is_due(self.input_clock())
            || !self.safe_corridor_valid(position, hover)
            || self.interactive_layers(key.root).any(|layer| {
                self.layers.menu_group(layer.root) == Some(group)
                    && self.bounds(layer.root).is_some_and(|bounds| {
                        self.visible_rect(layer.root, bounds)
                            .is_some_and(|bounds| bounds.contains(point[0], point[1]))
                    })
            })
        {
            return None;
        }
        let (anchor, bounds, side) = self.corridor_target(self.layers.layer(hover.layer)?, None)?;
        hover
            .geometry
            .advance_from_anchor(
                self.visible_anchor_bounds(key.root, anchor),
                bounds,
                side,
                position.point,
                point,
            )
            .then_some((anchor, hover.layer))
    }

    /// Probes the active menu's trigger branch when its shield blocks a pointer move.
    pub fn menu_bar_hit_test(
        &self,
        surface: NodeId,
        menu: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        self.menu_bar_hit_test_for_device(
            surface,
            menu,
            (InputDeviceId::DEFAULT, PointerId::Mouse),
            point,
            filter,
        )
    }

    /// Resolves a menu bar trigger against the originating pointer's safe corridor.
    pub fn menu_bar_hit_test_for_device(
        &self,
        surface: NodeId,
        menu: NodeId,
        (device, id): (InputDeviceId, PointerId),
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        self.menu_bar_hit_test_for(
            HoverKey {
                root: surface,
                device,
                id,
            },
            menu,
            point,
            filter,
        )
    }

    fn menu_bar_hit_test_for(
        &self,
        key: HoverKey,
        menu: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        let surface = key.root;
        if self.top_interactive_overlay_for(surface, Some(menu))?.root != menu
            || !point.into_iter().all(f32::is_finite)
            || self.input.pointer_positions.iter().any(|p| {
                p.key() == key
                    && p.point == point
                    && p.corridor
                        .is_some_and(|hover| hover.layer == menu && hover.geometry.is_active())
            })
            || self.surface_mapping(surface).is_some_and(|mapping| {
                mapping.has_letterbox() && !mapping.contains_logical_point(point)
            })
        {
            return None;
        }
        let group = self.layers.menu_group(menu)?;
        let anchor = self.layers.layer(group)?.anchor?;
        if !self.can_interact_for_seat(
            surface,
            self.pointer_device_seat(key.device),
            anchor,
            Interaction::Activate,
        ) {
            return None;
        }
        let branch = if self.is_within(anchor, surface) {
            surface
        } else {
            self.routed_root(anchor)
        };
        let hit = |root| self.hit_branch::<false>(root, point, filter);
        let eligible = |id| {
            self.ancestors(id)
                .all(|node| self.eligibility(node).allows(Interaction::Pointer))
        };
        for layer in self
            .interactive_layers(surface)
            .rev()
            .filter(|layer| layer.occlude && self.layer_matches_mount(*layer, Some(menu)))
        {
            if layer.root == branch {
                return hit(branch).filter(|&id| eligible(id));
            }
            if self.layers.menu_group(layer.root) == Some(group) {
                if hit(layer.root).is_some() {
                    return None;
                }
                continue;
            }
            if layer.kind.traps_focus() || hit(layer.root).is_some() {
                return None;
            }
        }
        (branch == surface).then(|| {
            hit(branch).filter(|&id| {
                eligible(id)
                    && self
                        .layer_mount(menu)
                        .is_none_or(|owner| self.mount_scope(id) == Some(owner))
            })
        })?
    }

    pub(super) fn reconcile_safe_corridor(
        &mut self,
        position: PointerPosition,
        hit: Option<NodeId>,
    ) -> Option<NodeId> {
        let Some(mut hover) = position.corridor.filter(|hover| {
            hover.geometry.is_active() && !hover.deadline.is_due(self.input_clock())
        }) else {
            return hit;
        };
        let anchor = (|| {
            let layer = self
                .corridor_layers(position.root, position.point)
                .find(|layer| layer.root == hover.layer)?;
            let (anchor, bounds, side) = self.corridor_target(layer, hit)?;
            hover
                .geometry
                .advance_from_anchor(
                    self.visible_anchor_bounds(position.root, anchor),
                    bounds,
                    side,
                    position.point,
                    position.point,
                )
                .then_some(anchor)
        })();
        if let Some(current) = self
            .input
            .pointer_positions
            .iter_mut()
            .find(|p| p.key() == position.key())
        {
            hover.raw_hit = hit;
            current.corridor = anchor.map(|_| hover);
        }
        anchor.or(hit)
    }

    pub(crate) fn has_safe_corridor_work(&self) -> bool {
        self.input
            .pointer_positions
            .iter()
            .any(|p| p.corridor.is_some_and(|hover| hover.geometry.is_active()))
    }

    pub(crate) fn clear_layer_hover_corridors(&mut self, layer: NodeId) {
        for position in &mut self.input.pointer_positions {
            if position.corridor.is_some_and(|hover| hover.layer == layer) {
                position.corridor = None;
                position.hit = None;
            }
        }
    }

    pub(crate) fn safe_corridor_wake(&self, root: NodeId, now: u64) -> Option<u64> {
        let clock = self.input_clock();
        self.input
            .pointer_positions
            .iter()
            .filter(|position| position.root == root)
            .filter_map(|position| {
                let hover = position.corridor?;
                (hover.geometry.is_active() && self.safe_corridor_valid(*position, hover))
                    .then(|| hover.deadline.deadline_ns(clock, now))
            })
            .min()
    }

    pub(crate) fn tick_safe_corridors(&mut self) -> bool {
        let mut busy = false;
        for index in 0..self.input.pointer_positions.len() {
            let position = self.input.pointer_positions[index];
            let Some(mut hover) = position.corridor.filter(|hover| hover.geometry.is_active())
            else {
                continue;
            };
            if !self.safe_corridor_valid(position, hover) {
                self.input.pointer_positions[index].corridor = None;
                self.input.pointer_positions[index].hit = None;
                self.invalidate_pointer_geometry();
                continue;
            }
            if !hover.deadline.is_due(self.input_clock()) {
                continue;
            }
            hover.geometry.remaining = 0.0;
            let menu = self
                .layers()
                .layer(hover.layer)
                .is_some_and(|layer| layer.kind == LayerKind::Menu);
            self.input.pointer_positions[index].corridor =
                (menu || hover.geometry.is_active()).then_some(hover);
            busy = true;
            if hover.geometry.is_active() {
                continue;
            }
            let hit = if position.filtered {
                hover
                    .raw_hit
                    .filter(|&hit| self.filtered_hit_still_visible(hit, position.point))
            } else {
                self.hit_test(position.root, position.point)
            };
            self.hover_at_for(position.key(), position.point, hit);
        }
        busy
    }

    fn safe_corridor_valid(&self, position: PointerPosition, hover: HoverCorridor) -> bool {
        self.window_has_focus(position.root)
            && self.pointer_hover_eligible_for_device(position.device, position.id)
            && self.capture_for(position.device, position.id).is_none()
            && self
                .legacy_transfer_for(position.device, position.id)
                .is_none()
            && self
                .corridor_layers(position.root, position.point)
                .any(|layer| layer.root == hover.layer)
    }

    /// Takes a settled submenu hover after the caller advances time and lays out the tree.
    /// An empty hit means the pointer settled outside an eligible target.
    pub fn take_rested_submenu_hover_update(
        &mut self,
    ) -> Option<(NodeId, Option<NodeId>, ChangeSource)> {
        let (surface, (_, id), hit) = self.take_rested_submenu_pointer_hover()?;
        Some((surface, hit, id.source()))
    }

    /// Takes a settled hover with its originating surface and physical pointer.
    pub fn take_rested_submenu_pointer_hover(
        &mut self,
    ) -> Option<(NodeId, (InputDeviceId, PointerId), Option<NodeId>)> {
        while let Some(index) = self
            .input
            .pointer_positions
            .iter()
            .position(|p| p.corridor.is_some_and(|hover| !hover.geometry.is_active()))
        {
            let position = self.input.pointer_positions[index];
            let hover = self.input.pointer_positions[index].corridor.take()?;
            if self.safe_corridor_valid(position, hover) {
                return Some((position.root, (position.device, position.id), position.hit));
            }
        }
        None
    }

    /// Takes the next settled submenu hover with a target.
    pub fn take_rested_submenu_hover(&mut self) -> Option<(NodeId, NodeId, ChangeSource)> {
        while let Some((surface, hit, source)) = self.take_rested_submenu_hover_update() {
            if let Some(hit) = hit {
                return Some((surface, hit, source));
            }
        }
        None
    }
}
