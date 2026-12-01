//! Pointer intent for cascading menu layers.

use fret_render::Rect;

use super::{HitFilter, PointerPosition};
use crate::{
    ChangeSource, NodeId, UiTree,
    behaviors::{Interaction, PlacementSide},
};

const EDGE_PADDING: f32 = 8.0;
const JITTER: f32 = 1.0;
const REST_SECONDS: f32 = 0.3;

#[derive(Debug, Clone, Copy)]
pub(super) struct SubmenuHover {
    pub(super) layer: NodeId,
    apex: [f32; 2],
    last_motion: [f32; 2],
    remaining: f32,
    raw_hit: Option<NodeId>,
}

impl SubmenuHover {
    pub(super) fn new(layer: NodeId, apex: [f32; 2]) -> Self {
        Self {
            layer,
            apex,
            last_motion: apex,
            remaining: REST_SECONDS,
            raw_hit: None,
        }
    }

    pub(super) fn is_active(self) -> bool {
        self.remaining > 0.0
    }

    pub(super) fn advance(
        &mut self,
        bounds: Rect,
        side: Option<PlacementSide>,
        from: [f32; 2],
        point: [f32; 2],
        hit: Option<NodeId>,
    ) -> bool {
        let Some((axis, edge, low, high)) = self.edge(bounds, side) else {
            return false;
        };
        let cross = 1 - axis;
        let progress = (point[axis] - self.apex[axis]) / (edge - self.apex[axis]);
        let start = self.apex[cross];
        if !(0.0..=1.0).contains(&progress)
            || !(start + (low - start) * progress..=start + (high - start) * progress)
                .contains(&point[cross])
            || (point[axis] - edge).abs() > (from[axis] - edge).abs() + JITTER
        {
            return false;
        }
        if (point[0] - self.last_motion[0]).hypot(point[1] - self.last_motion[1]) > JITTER {
            self.last_motion = point;
            self.remaining = REST_SECONDS;
        }
        self.raw_hit = hit;
        true
    }

    fn edge(self, bounds: Rect, side: Option<PlacementSide>) -> Option<(usize, f32, f32, f32)> {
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
        let edge = if self.apex[axis] <= start {
            start
        } else if self.apex[axis] >= start + size {
            start + size
        } else {
            return None;
        };
        let [low, size] = axes[1 - axis];
        (edge != self.apex[axis]).then_some((
            axis,
            edge,
            low - EDGE_PADDING,
            low + size + EDGE_PADDING,
        ))
    }
}

impl UiTree {
    pub(super) fn submenu_corridor(
        &self,
        surface: NodeId,
        hit: Option<NodeId>,
    ) -> Option<(NodeId, NodeId, Rect, Option<PlacementSide>)> {
        let layer = self.top_interactive_overlay(surface)?;
        let anchor = layer.anchor.filter(|_| layer.parent_layer.is_some())?;
        if hit.is_some_and(|hit| self.is_within(hit, layer.root) || self.is_within(hit, anchor)) {
            return None;
        }
        let menu = self.visible_rect(layer.root, self.bounds(layer.root)?)?;
        let side = self.layer_placement(layer.root).map(|placed| placed.side);
        Some((layer.root, anchor, menu, side))
    }

    /// Probes the active menu's trigger branch when its shield blocks a pointer move.
    pub fn menu_bar_hit_test(
        &self,
        surface: NodeId,
        menu: NodeId,
        point: [f32; 2],
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        if self.top_interactive_overlay(surface)?.root != menu
            || !point.into_iter().all(f32::is_finite)
            || self.input.pointer_positions.iter().any(|p| {
                p.root == surface
                    && p.point == point
                    && p.submenu_hover
                        .is_some_and(|hover| hover.layer == menu && hover.is_active())
            })
            || self.surface_mapping(surface).is_some_and(|mapping| {
                mapping.has_letterbox()
                    && !mapping
                        .viewport()
                        .size
                        .into_iter()
                        .zip(point)
                        .all(|(extent, coord)| (0.0..extent).contains(&coord))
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
            .filter(|layer| layer.occlude)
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
        (branch == surface).then(|| hit(branch).filter(|&id| eligible(id)))?
    }

    pub(super) fn reconcile_submenu_hover(
        &mut self,
        position: PointerPosition,
        hit: Option<NodeId>,
    ) -> Option<NodeId> {
        let Some(mut hover) = position.submenu_hover.filter(|hover| hover.is_active()) else {
            return hit;
        };
        let anchor = (|| {
            let (layer, anchor, bounds, side) = self.submenu_corridor(position.root, hit)?;
            (layer == hover.layer
                && hover.advance(bounds, side, position.point, position.point, hit))
            .then_some(anchor)
        })();
        if let Some(current) = self
            .input
            .pointer_positions
            .iter_mut()
            .find(|p| p.root == position.root && p.id == position.id)
        {
            current.submenu_hover = anchor.map(|_| hover);
        }
        anchor.or(hit)
    }

    pub(crate) fn has_submenu_hover_work(&self) -> bool {
        self.input
            .pointer_positions
            .iter()
            .any(|p| p.submenu_hover.is_some_and(SubmenuHover::is_active))
    }

    pub(crate) fn tick_submenu_hovers(&mut self, dt: f32) -> bool {
        let mut busy = false;
        for index in 0..self.input.pointer_positions.len() {
            let position = self.input.pointer_positions[index];
            let Some(mut hover) = position.submenu_hover.filter(|hover| hover.is_active()) else {
                continue;
            };
            hover.remaining = (hover.remaining - dt).max(0.0);
            let valid = self.submenu_hover_valid(position, hover);
            self.input.pointer_positions[index].submenu_hover = valid.then_some(hover);
            busy |= valid;
            if !valid || hover.is_active() {
                continue;
            }
            let hit = if position.filtered {
                hover.raw_hit
            } else {
                self.hit_test(position.root, position.point)
            };
            self.hover_at(position.root, position.id, position.point, hit);
        }
        busy
    }

    fn submenu_hover_valid(&self, position: PointerPosition, hover: SubmenuHover) -> bool {
        self.window_has_focus(position.root)
            && self.active_input_device() == position.id.device()
            && self.capture(position.id).is_none()
            && self.drag_session().is_none()
            && self
                .top_interactive_overlay(position.root)
                .is_some_and(|layer| layer.root == hover.layer)
    }

    /// Takes a settled submenu hover after the caller advances time and lays out the tree.
    pub fn take_rested_submenu_hover(&mut self) -> Option<(NodeId, NodeId, ChangeSource)> {
        while let Some(index) = self
            .input
            .pointer_positions
            .iter()
            .position(|p| p.submenu_hover.is_some_and(|hover| !hover.is_active()))
        {
            let position = self.input.pointer_positions[index];
            let hover = self.input.pointer_positions[index].submenu_hover.take()?;
            if self.submenu_hover_valid(position, hover)
                && let Some(hit) = position.hit
            {
                return Some((position.root, hit, position.id.source()));
            }
        }
        None
    }
}
