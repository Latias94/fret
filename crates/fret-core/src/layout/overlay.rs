//! Portal overlay roots are laid out after their host and placed from settled geometry.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use fret_render::{Homography2d, Rect};
use rustc_hash::FxHashSet;
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;

use crate::behaviors::{
    Layer, PlacedLayer, Placement, PlacementAdjustments, PlacementAlign, PlacementSide,
    PlacementTarget, PortalHost, compute_placement,
};
use crate::runtime::finite_or_zero;
use crate::tree::{LayerProjection, release_column};
use crate::{NodeId, SeatId, TreeError, UiTree};

/// Logical attachment of a portal to its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPlacement {
    /// Above the anchor at inline start.
    TopStart,
    /// Centered above the anchor.
    Top,
    /// Above the anchor at inline end.
    TopEnd,
    /// Below the anchor at inline start.
    BottomStart,
    /// Centered below the anchor.
    Bottom,
    /// Below the anchor at inline end.
    BottomEnd,
    /// Centered on the anchor's inline-start side.
    Start,
    /// Centered on the anchor's inline-end side.
    End,
}

/// Placement of a retained `@portal` root relative to an anchor on the same surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorPlacementSpec {
    /// Live target supplying the viewport-space anchor rectangle.
    pub target: NodeId,
    /// Preferred logical attachment.
    pub placement: AnchorPlacement,
    /// Translation in logical inline and block viewport pixels.
    pub offset: [f32; 2],
    /// Use the opposite side when it has less primary-axis overflow.
    pub flip: bool,
    /// Slide the placed rectangle inside the viewport on both axes.
    pub clamp_to_viewport: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Overlay {
    pub(super) panel: NodeId,
    pub(super) anchor: Option<AnchorPlacementSpec>,
}

#[derive(Debug, Default)]
pub(super) struct Overlays {
    entries: SparseSecondaryMap<NodeId, Overlay>,
    pub(super) pending: Vec<(NodeId, Overlay)>,
}

impl Overlays {
    pub(super) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(record, "layout.overlays.entries", self.entries);
        release_column(record, "layout.overlays.pending", self.pending);
    }

    pub(super) fn get(&self, root: NodeId) -> Option<Overlay> {
        self.entries.get(root).copied()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn remove(&mut self, root: NodeId) {
        self.entries.remove(root);
    }
}

impl UiTree {
    /// Opens an overlay on a portal host. Its available space comes from the panel's
    /// content box. An unanchored overlay starts at the panel's logical start and top edges.
    pub fn open_portal_overlay(
        &mut self,
        host: PortalHost,
        layer: Layer,
        anchor: Option<AnchorPlacementSpec>,
    ) -> Result<(), TreeError> {
        self.open_portal_overlay_for_seat(host, layer, anchor, SeatId::PRIMARY)
    }

    /// Opens an overlay portal owned by a specific input seat so seat retirement
    /// closes only that seat's layers.
    pub fn open_portal_overlay_for_seat(
        &mut self,
        host: PortalHost,
        layer: Layer,
        anchor: Option<AnchorPlacementSpec>,
        seat: SeatId,
    ) -> Result<(), TreeError> {
        let root = layer.root;
        let overlay = Overlay {
            panel: host.panel(),
            anchor,
        };
        self.validate_overlay(root, overlay)?;
        // Use the existing layer lifecycle, paint order, focus routing, and clip host.
        self.open_portal(host, layer, None, None, seat)?;
        self.set_anchor_placement(root, anchor)
    }

    /// Applies or clears an anchor on an open portal. The portal uses the single-pass
    /// overlay plane after calling this method, including when the anchor is absent.
    pub fn set_anchor_placement(
        &mut self,
        root: NodeId,
        mut anchor: Option<AnchorPlacementSpec>,
    ) -> Result<(), TreeError> {
        let panel = self.portal_parent(root).ok_or(TreeError::InvalidLayer)?;
        if let Some(anchor) = &mut anchor {
            anchor.offset = anchor
                .offset
                .map(|value| super::node::solver_length(value, false));
        }
        let overlay = Overlay { panel, anchor };
        self.validate_overlay(root, overlay)?;
        if self.layout.overlays.get(root) != Some(overlay) {
            self.layout.overlays.entries.insert(root, overlay);
            self.mark_dirty(root, crate::DirtyFlags::STYLE | crate::DirtyFlags::LAYOUT);
        }
        Ok(())
    }

    fn validate_overlay(&self, root: NodeId, overlay: Overlay) -> Result<(), TreeError> {
        use std::iter::successors;
        self.kind(root).ok_or(TreeError::MissingNode)?;
        let surface = self
            .layer_surface(root)
            .unwrap_or_else(|| self.interaction_root(overlay.panel));
        if overlay.anchor.is_some_and(|anchor| {
            self.kind(anchor.target).is_none() || !self.anchor_presents_on(surface, anchor.target)
        }) {
            return Err(TreeError::InvalidLayer);
        }
        let dependencies = |overlay: Overlay| {
            [
                Some(overlay.panel),
                overlay.anchor.map(|anchor| anchor.target),
            ]
        };
        let mut visited = FxHashSet::default();
        let mut next: SmallVec<[NodeId; 8]> = dependencies(overlay).into_iter().flatten().collect();
        while let Some(node) = next.pop() {
            for id in successors(Some(node), |&id| self.parent(id)) {
                if id == root {
                    return Err(TreeError::InvalidLayer);
                }
                if !visited.insert(id) {
                    break;
                }
                if let Some(overlay) = self.layout.overlays.get(id) {
                    next.extend(dependencies(overlay).into_iter().flatten());
                } else if let Some(panel) = self.portal_parent(id) {
                    next.push(panel);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn has_portal_overlay(&self, root: NodeId) -> bool {
        self.layout.overlays.get(root).is_some()
    }

    pub(crate) fn has_anchored_portal_overlay(&self, root: NodeId) -> bool {
        self.portal_anchor_target(root).is_some()
    }

    pub(crate) fn portal_anchor_target(&self, root: NodeId) -> Option<NodeId> {
        Some(self.layout.overlays.get(root)?.anchor?.target)
    }

    pub(crate) fn portal_anchor_is_live(&self, root: NodeId) -> bool {
        self.layout
            .overlays
            .get(root)
            .and_then(|overlay| overlay.anchor)
            .is_none_or(|anchor| {
                self.is_available(anchor.target)
                    && self
                        .layer_surface(root)
                        .is_some_and(|surface| self.anchor_presents_on(surface, anchor.target))
            })
    }

    pub(crate) fn forget_portal_overlay(&mut self, root: NodeId) {
        self.layout.overlays.remove(root);
    }

    pub(super) fn place_portal_overlay(
        &mut self,
        root: NodeId,
        overlay: Overlay,
        viewport: Rect,
    ) -> Option<()> {
        let surface = self.layer_surface(root)?;
        let panel = overlay.panel;
        let inner = self.local_content_bounds(panel)?;
        let bounds = self.local_bounds(root)?;
        let panel_world = self.world_homography(panel)?;
        let rtl = self.resolved_layout_direction(panel).is_rtl();
        let local_x = if rtl {
            inner.x + inner.width - bounds.width
        } else {
            inner.x
        };
        let local = [local_x, inner.y];
        let local_box = Rect::new(local[0], local[1], bounds.width, bounds.height);
        let panel_box = panel_world.bounds(local_box)?;
        let (target, anchor_point, side, align, placed, local) = if let Some(spec) = overlay.anchor
        {
            use AnchorPlacement as A;
            use PlacementAlign::{Center, End, Start};
            use PlacementSide::{Above, Below, Left, Right};
            let rect = self
                .is_available(spec.target)
                .then(|| self.visual_bounds(spec.target))
                .flatten()?;
            let rtl = self.resolved_layout_direction(spec.target).is_rtl();
            let start = if rtl { End } else { Start };
            let end = if rtl { Start } else { End };
            let (side, align) = match spec.placement {
                A::TopStart => (Above, start),
                A::Top => (Above, Center),
                A::TopEnd => (Above, end),
                A::BottomStart => (Below, start),
                A::Bottom => (Below, Center),
                A::BottomEnd => (Below, end),
                A::Start => (if rtl { Right } else { Left }, Center),
                A::End => (if rtl { Left } else { Right }, Center),
            };
            let reference = Rect::new(
                rect.x + if rtl { -spec.offset[0] } else { spec.offset[0] },
                rect.y + spec.offset[1],
                rect.width,
                rect.height,
            );
            let mut adjustments = PlacementAdjustments::empty();
            let flip = match side {
                Above | Below => PlacementAdjustments::FLIP_Y,
                Left | Right => PlacementAdjustments::FLIP_X,
            };
            adjustments.set(flip, spec.flip);
            adjustments.set(
                PlacementAdjustments::SLIDE_X | PlacementAdjustments::SLIDE_Y,
                spec.clamp_to_viewport,
            );
            let (placed, side) = compute_placement(
                reference,
                [panel_box.width, panel_box.height],
                viewport,
                Placement {
                    side,
                    align,
                    adjustments,
                    gap: 0.0,
                    margin: 0.0,
                },
            );
            let origin = panel_world.point(local)?;
            let local = panel_world.unproject([
                origin[0] + (placed.x - panel_box.x),
                origin[1] + (placed.y - panel_box.y),
            ])?;
            let (local, placed) = if spec.clamp_to_viewport {
                clamp_projective_rect(panel_world, local, [bounds.width, bounds.height], viewport)?
            } else {
                (
                    local,
                    panel_world.bounds(Rect::new(
                        local[0],
                        local[1],
                        bounds.width,
                        bounds.height,
                    ))?,
                )
            };
            (
                PlacementTarget::Anchor(spec.target),
                [
                    reference.x + reference.width * 0.5,
                    reference.y + reference.height * 0.5,
                ],
                side,
                align,
                placed,
                local,
            )
        } else {
            (
                PlacementTarget::Point(local),
                [panel_box.x, panel_box.y],
                PlacementSide::Below,
                PlacementAlign::Start,
                panel_box,
                local,
            )
        };
        let projection = LayerProjection {
            offset: [local[0] - bounds.x, local[1] - bounds.y].map(finite_or_zero),
            origin: [0.5; 2],
        };
        self.publish_overlay_placement(
            root,
            PlacedLayer {
                target,
                surface,
                anchor_point,
                side,
                align,
                available_size: [inner.width, inner.height],
                arrow: None,
                bounds: placed,
            },
            projection,
        );
        Some(())
    }
}

fn clamp_projective_rect(
    transform: Homography2d,
    mut origin: [f32; 2],
    size: [f32; 2],
    viewport: Rect,
) -> Option<([f32; 2], Rect)> {
    let projective = transform.0[0][2] != 0.0 || transform.0[1][2] != 0.0;
    let mut projected = transform.bounds(Rect::new(origin[0], origin[1], size[0], size[1]))?;
    if !projective {
        return Some((origin, projected));
    }
    for _ in 0..4 {
        let mut adjusted = false;
        for axis in 0..2 {
            let start = [projected.x, projected.y][axis];
            let end = [
                projected.x + projected.width,
                projected.y + projected.height,
            ][axis];
            let view_start = [viewport.x, viewport.y][axis];
            let view_end = [viewport.x + viewport.width, viewport.y + viewport.height][axis];
            if start >= view_start && end <= view_end {
                continue;
            }
            let current = transform.point(origin)?;
            let mut edge = origin;
            let step = 1.0_f32;
            let next = transform.point(if axis == 0 {
                [origin[0] + step, origin[1]]
            } else {
                [origin[0], origin[1] + step]
            })?;
            let positive = next[axis] > current[axis];
            let extent = size[axis];
            let toward_end = if end > view_end { positive } else { !positive };
            if toward_end {
                edge[axis] += extent;
            }
            let boundary = if end > view_end {
                view_end - 0.25
            } else {
                view_start + 0.25
            };
            let target = if axis == 0 {
                transform.unproject([boundary, current[1]])?
            } else {
                transform.unproject([current[0], boundary])?
            };
            origin[0] += target[0] - edge[0];
            origin[1] += target[1] - edge[1];
            projected = transform.bounds(Rect::new(origin[0], origin[1], size[0], size[1]))?;
            adjusted = true;
        }
        if !adjusted {
            break;
        }
    }
    (projected.x >= viewport.x - 0.01
        && projected.y >= viewport.y - 0.01
        && projected.x + projected.width <= viewport.x + viewport.width + 0.01
        && projected.y + projected.height <= viewport.y + viewport.height + 0.01)
        .then_some((origin, projected))
}
