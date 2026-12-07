//! Pointer intent for anchored layers.

use fret_render::Rect;

use super::{HitFilter, HoverKey, InputDeviceId, PointerId, PointerPosition};
use crate::{
    ChangeSource, NodeId, UiTree,
    behaviors::{Interaction, Layer, LayerKind, PlacementSide},
};

const EDGE_PADDING: f32 = 8.0;
const BRIDGE_TOLERANCE: f32 = 4.0;
const JITTER: f32 = 1.0;
const REST_SECONDS: f32 = 0.3;

#[derive(Debug, Clone, Copy)]
/// A triangle from the pointer's exit point to the near edge of an overlay.
pub struct SafeCorridor {
    apex: [f32; 2],
    last_motion: [f32; 2],
    remaining: f32,
}

impl SafeCorridor {
    pub fn new(apex: [f32; 2]) -> Self {
        Self {
            apex,
            last_motion: apex,
            remaining: REST_SECONDS,
        }
    }

    pub fn is_active(self) -> bool {
        self.remaining > 0.0
    }

    pub fn remaining_seconds(self) -> f32 {
        self.remaining
    }

    /// Tests motion toward the target and refreshes the rest timer after meaningful movement.
    pub fn advance(
        &mut self,
        bounds: Rect,
        side: Option<PlacementSide>,
        from: [f32; 2],
        point: [f32; 2],
    ) -> bool {
        if !self.is_active() {
            return false;
        }
        let Some((axis, edge, low, high, bridge_padding)) = self.edge(bounds, side) else {
            return false;
        };
        let cross = 1 - axis;
        let progress = (point[axis] - self.apex[axis]) / (edge - self.apex[axis]);
        let start = self.apex[cross];
        let low = (start - bridge_padding) * (1.0 - progress) + low * progress;
        let high = (start + bridge_padding) * (1.0 - progress) + high * progress;
        if !(0.0..=1.0).contains(&progress)
            || !(low..=high).contains(&point[cross])
            || (point[axis] - edge).abs() > (from[axis] - edge).abs() + JITTER
        {
            return false;
        }
        if (point[0] - self.last_motion[0]).hypot(point[1] - self.last_motion[1]) > JITTER {
            self.last_motion = point;
            self.remaining = REST_SECONDS;
        }
        true
    }

    /// Advances the rest timeout in caller-supplied seconds.
    pub fn tick(&mut self, dt: f32) {
        if dt.is_finite() && dt > 0.0 {
            self.remaining = (self.remaining - dt).max(0.0);
        }
    }

    fn edge(
        self,
        bounds: Rect,
        side: Option<PlacementSide>,
    ) -> Option<(usize, f32, f32, f32, f32)> {
        let [[x, width], [y, height]] = [[bounds.x, bounds.width], [bounds.y, bounds.height]];
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let axis = match side {
            Some(PlacementSide::Above | PlacementSide::Below) => 1,
            Some(PlacementSide::Left | PlacementSide::Right) => 0,
            None => usize::from(
                (y + height * 0.5 - self.apex[1]).abs() > (x + width * 0.5 - self.apex[0]).abs(),
            ),
        };
        let axes = [[x, width], [y, height]];
        let [start, size] = axes[axis];
        let apex = self.apex[axis];
        // Give a flush or slightly overlapping submenu edge a short approach in its opening direction.
        let bridge = match side {
            Some(PlacementSide::Right) if (start - apex).abs() < BRIDGE_TOLERANCE => {
                Some(apex + BRIDGE_TOLERANCE)
            }
            Some(PlacementSide::Left) if (start + size - apex).abs() < BRIDGE_TOLERANCE => {
                Some(apex - BRIDGE_TOLERANCE)
            }
            _ => None,
        };
        let edge = if let Some(bridge) = bridge {
            bridge
        } else if apex < start {
            start
        } else if apex > start + size {
            start + size
        } else {
            return None;
        };
        let [low, size] = axes[1 - axis];
        Some((
            axis,
            edge,
            low - EDGE_PADDING,
            low + size + EDGE_PADDING,
            bridge.map_or(0.0, |_| BRIDGE_TOLERANCE),
        ))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HoverCorridor {
    layer: NodeId,
    geometry: SafeCorridor,
    raw_hit: Option<NodeId>,
}

impl UiTree {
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
        }) && self.can_interact_in(key.root, anchor, Interaction::Activate)
    }

    fn corridor_target(
        &self,
        layer: Layer,
        hit: Option<NodeId>,
    ) -> Option<(NodeId, Rect, Option<PlacementSide>)> {
        let anchor = layer.placement_anchor()?;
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
        let (anchor, layer, geometry) =
            self.corridor_layers(key.root, point).find_map(|layer| {
                let (anchor, bounds, side) = self.corridor_target(layer, hit)?;
                let mut geometry = position
                    .corridor
                    .filter(|hover| hover.layer == layer.root && hover.geometry.is_active())
                    .map(|hover| hover.geometry)
                    .or_else(|| {
                        let over_anchor =
                            if let Some(filter) = filter {
                                self.input.hovers.iter().any(|(pointer, path)| {
                                    *pointer == key && path.contains(&anchor)
                                }) || self
                                    .menu_bar_hit_test_for(key, layer.root, from, Some(filter))
                                    .is_some_and(|hit| self.is_within(hit, anchor))
                            } else {
                                self.visible_anchor_bounds(key.root, anchor)
                                    .is_some_and(|bounds| bounds.contains(from[0], from[1]))
                            };
                        over_anchor.then(|| SafeCorridor::new(from))
                    })?;
                geometry
                    .advance(bounds, side, from, point)
                    .then_some((anchor, layer.root, geometry))
            })?;
        self.input.pointer_positions[index].corridor = Some(HoverCorridor {
            layer,
            geometry,
            raw_hit: hit,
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
            .advance(bounds, side, position.point, point)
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
        if !self.can_interact_in(surface, anchor, Interaction::Activate) {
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
        let Some(mut hover) = position.corridor.filter(|hover| hover.geometry.is_active()) else {
            return hit;
        };
        let anchor = (|| {
            let layer = self
                .corridor_layers(position.root, position.point)
                .find(|layer| layer.root == hover.layer)?;
            let (anchor, bounds, side) = self.corridor_target(layer, hit)?;
            hover
                .geometry
                .advance(bounds, side, position.point, position.point)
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

    pub(crate) fn tick_safe_corridors(&mut self, dt: f32) -> bool {
        let mut busy = false;
        for index in 0..self.input.pointer_positions.len() {
            let position = self.input.pointer_positions[index];
            let Some(mut hover) = position.corridor.filter(|hover| hover.geometry.is_active())
            else {
                continue;
            };
            hover.geometry.tick(dt);
            if !self.safe_corridor_valid(position, hover) {
                self.input.pointer_positions[index].corridor = None;
                self.input.pointer_positions[index].hit = None;
                self.invalidate_pointer_geometry();
                continue;
            }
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
            && self.active_input_device() == position.id.device()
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
