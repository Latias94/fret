//! Portal overlay roots are laid out after their host and placed from settled geometry.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use fret_render::Rect;
use rustc_hash::FxHashSet;
use slotmap::SparseSecondaryMap;
use smallvec::SmallVec;

use crate::behaviors::{
    FloatingEngine, GeometryInput, Layer, PlacementAlign, PlacementPipeline, PlacementSide,
    PlacementTarget, PortalHost,
};
use crate::tree::release_column;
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
    /// On the anchor's inline-start side, aligned at block start.
    StartStart,
    /// Centered on the anchor's inline-start side.
    Start,
    /// On the anchor's inline-start side, aligned at block end.
    StartEnd,
    /// On the anchor's inline-end side, aligned at block start.
    EndStart,
    /// Centered on the anchor's inline-end side.
    End,
    /// On the anchor's inline-end side, aligned at block end.
    EndEnd,
}

impl AnchorPlacement {
    /// All placements in logical order, from block start through inline end.
    pub const ALL: [Self; 12] = [
        Self::TopStart,
        Self::Top,
        Self::TopEnd,
        Self::BottomStart,
        Self::Bottom,
        Self::BottomEnd,
        Self::StartStart,
        Self::Start,
        Self::StartEnd,
        Self::EndStart,
        Self::End,
        Self::EndEnd,
    ];

    /// Projects the logical side and alignment into physical edges.
    pub fn resolve_side_align(self, rtl: bool) -> (PlacementSide, PlacementAlign) {
        let (side, align) = self.logical_side_align();
        if !rtl {
            return (side, align);
        }
        match side {
            PlacementSide::Above | PlacementSide::Below => (side, align.mirrored()),
            PlacementSide::Left => (PlacementSide::Right, align),
            PlacementSide::Right => (PlacementSide::Left, align),
        }
    }

    /// Converts physical edges back to the equivalent logical placement.
    pub fn from_side_align(side: PlacementSide, align: PlacementAlign, rtl: bool) -> Self {
        use PlacementAlign::{Center, End, Start};
        use PlacementSide::{Above, Below, Left, Right};
        let (side, align) = match (side, rtl) {
            (Above | Below, true) => (side, align.mirrored()),
            (Left, true) => (Right, align),
            (Right, true) => (Left, align),
            (_, false) => (side, align),
        };
        match (side, align) {
            (Above, Start) => Self::TopStart,
            (Above, Center) => Self::Top,
            (Above, End) => Self::TopEnd,
            (Below, Start) => Self::BottomStart,
            (Below, Center) => Self::Bottom,
            (Below, End) => Self::BottomEnd,
            (Left, Start) => Self::StartStart,
            (Left, Center) => Self::Start,
            (Left, End) => Self::StartEnd,
            (Right, Start) => Self::EndStart,
            (Right, Center) => Self::End,
            (Right, End) => Self::EndEnd,
        }
    }

    /// The published alignment, independent of layout direction.
    pub fn logical_align(self) -> PlacementAlign {
        self.logical_side_align().1
    }

    fn logical_side_align(self) -> (PlacementSide, PlacementAlign) {
        use PlacementAlign::{Center, End, Start};
        use PlacementSide::{Above, Below, Left, Right};
        match self {
            Self::TopStart => (Above, Start),
            Self::Top => (Above, Center),
            Self::TopEnd => (Above, End),
            Self::BottomStart => (Below, Start),
            Self::Bottom => (Below, Center),
            Self::BottomEnd => (Below, End),
            Self::StartStart => (Left, Start),
            Self::Start => (Left, Center),
            Self::StartEnd => (Left, End),
            Self::EndStart => (Right, Start),
            Self::End => (Right, Center),
            Self::EndEnd => (Right, End),
        }
    }
}

/// Placement of a retained `@portal` root relative to an anchor on the same surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorPlacementSpec {
    /// Live target supplying the viewport-space anchor rectangle.
    pub target: NodeId,
    /// Preferred logical attachment.
    pub placement: AnchorPlacement,
    /// Pre-placement reference translation in logical `[inline, block]` viewport pixels.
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
        let inner = self.local_content_bounds(overlay.panel)?;
        let bounds = self.local_bounds(root)?;
        let size = [bounds.width, bounds.height];
        let local = FloatingEngine::panel_start(
            inner,
            size,
            self.resolved_layout_direction(overlay.panel).is_rtl(),
        );
        let target = overlay
            .anchor
            .map_or(PlacementTarget::Point(local), |spec| {
                PlacementTarget::Anchor(spec.target)
            });
        let mut input = GeometryInput::new(surface, target, viewport, size);
        input.local_origin = local;
        input.local_to_collision = Some(self.world_homography(overlay.panel)?);
        let outcome = if let Some(spec) = overlay.anchor {
            if !self.is_available(spec.target) {
                return None;
            }
            let layout = self.bounds(spec.target)?;
            input.reference = Some(self.visual_bounds(spec.target)?);
            input.visible_reference = self.visible_anchor_rect(spec.target, layout, viewport);
            input.reference_layout_width = Some(layout.width);
            input.reference_clip = self.clip_in_surface(spec.target);
            input.rtl = self.resolved_layout_direction(spec.target).is_rtl();
            let plan = FloatingEngine::resolve(input, &PlacementPipeline::from_anchor_spec(spec));
            FloatingEngine::finish(&plan, size)
        } else {
            FloatingEngine::place_at_local_origin(input, [inner.width, inner.height])
        };
        let placed = outcome.placed()?;
        if self.publish_overlay_placement(root, placed, placed.projection(bounds)) {
            self.publish_placement_metrics_change();
        }
        Some(())
    }
}
