mod geometry;
mod pipeline;

use bitflags::bitflags;
use fret_render::Rect;

use super::Layer;
use crate::{
    AttrChannel, DirtyFlags, NodeId, PseudoState, UiTree,
    layout::{AnchorGeometry, ArrowLayout},
    tree::LayerProjection,
};

pub use geometry::{
    FitPlan, FitStatus, FloatingEngine, GeometryInput, PlacementOutcome, PlacementStatus,
    PlacementVisibility,
};
pub use pipeline::{FallbackStrategy, PlacementConfigError, PlacementPipeline, PlacementStep};

/// Reference geometry used to place an independently presented layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlacementTarget {
    /// Uses a live node's presented bounds as the reference rectangle.
    Anchor(NodeId),
    /// Centers content in the logical viewport.
    ViewportCenter,
    /// Vertically offset from the top of the logical viewport.
    ViewportTop(f32),
    /// Surface-local logical coordinates. Inline alignment follows the placed node's direction.
    Point([f32; 2]),
    /// Virtual reference in placement coordinates, including zero-area points and carets.
    Rect(Rect),
}

bitflags! {
    /// Additional constraints on the measured border box of placed content.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct PlacementSize: u8 {
        /// Requests the anchor's width as the layer width, subject to available space.
        const MATCH_ANCHOR_WIDTH = 1 << 0;
        /// Requests at least the anchor's width when space permits.
        const MIN_ANCHOR_WIDTH = 1 << 1;
        /// Caps measurement along the axis toward the resolved placement side.
        const FIT_AVAILABLE_MAIN = 1 << 2;
        /// Caps measurement along the axis parallel to the resolved placement edge.
        const FIT_AVAILABLE_CROSS = 1 << 3;
    }
}

impl PlacementSize {
    /// Reads whitespace- or comma-separated sizing flags from an authored layer.
    pub fn from_names(names: &str) -> Self {
        names
            .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
            .map(|mode| match mode {
                "match-anchor-width" => Self::MATCH_ANCHOR_WIDTH,
                "min-anchor-width" => Self::MIN_ANCHOR_WIDTH,
                "fit-available-main" => Self::FIT_AVAILABLE_MAIN,
                "fit-available-cross" => Self::FIT_AVAILABLE_CROSS,
                _ => Self::empty(),
            })
            .fold(Self::empty(), |flags, flag| flags | flag)
    }
}

/// Resolved layout geometry for a placed layer, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct PlacedLayer {
    /// Surface on which the layer is presented.
    pub surface: NodeId,
    /// Reference used to place the layer.
    pub target: PlacementTarget,
    /// Attachment point in the placement coordinate space.
    pub anchor_point: [f32; 2],
    /// Resolved side after applying overflow adjustments.
    pub side: PlacementSide,
    /// Resolved logical alignment along the attachment edge.
    pub align: PlacementAlign,
    /// Arrow geometry when there is an anchor edge to point toward.
    pub arrow: Option<ArrowLayout>,
    /// Available width and height in logical pixels after accounting for the resolved side,
    /// viewport margin, and anchor gap.
    pub available_size: [f32; 2],
    /// The placed border box in the entry point's placement space, before popup motion.
    /// Retained panel layers use panel-local coordinates. Declarative portals use surface coordinates.
    pub bounds: Rect,
    local_bounds: Rect,
    surface_bounds: Rect,
    visibility: PlacementVisibility,
    overflowed_viewport: bool,
    fit_status: FitStatus,
    transform_origin: [f32; 2],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerFit {
    plan: FitPlan,
    pub(crate) constraints: PlacementConstraints,
}

/// Border-box constraints in the popup's local layout units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacementConstraints {
    /// Maximum width and height, when constrained.
    pub max: [Option<f32>; 2],
    /// Width requested by matching or raising the intrinsic width to the reference width.
    pub width: Option<f32>,
}

impl PlacementConstraints {
    pub(crate) fn base(placement: Placement, viewport: Rect) -> Self {
        Self {
            max: placement.max_size(viewport),
            width: None,
        }
    }
}

/// Physical side of the placement reference on which the layer opens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementSide {
    /// Place the layer above the reference.
    Above,
    /// Place the layer below the reference.
    #[default]
    Below,
    /// Place the layer to the left of the reference.
    Left,
    /// Place the layer to the right of the reference.
    Right,
}

impl PlacementSide {
    fn axis(self) -> usize {
        usize::from(matches!(self, Self::Above | Self::Below))
    }

    fn before(self) -> bool {
        matches!(self, Self::Above | Self::Left)
    }

    fn opposite(self) -> Self {
        match self {
            Self::Above => Self::Below,
            Self::Below => Self::Above,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Above => "top",
            Self::Below => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// Aligns content parallel to the placement edge. Inline alignment follows layout direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementAlign {
    /// Align with the starting edge of the reference.
    #[default]
    Start,
    /// Align with the reference midpoint.
    Center,
    /// Align with the ending edge of the reference.
    End,
}

impl PlacementAlign {
    fn fraction(self) -> f32 {
        match self {
            Self::Start => 0.0,
            Self::Center => 0.5,
            Self::End => 1.0,
        }
    }

    pub(crate) fn mirrored(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::Center => Self::Center,
            Self::End => Self::Start,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Center => "center",
            Self::End => "end",
        }
    }
}

bitflags! {
    /// Adjustments allowed when a measured layer would overflow the viewport.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PlacementAdjustments: u8 {
        /// Try the opposite side for left or right placement.
        const FLIP_X = 1 << 0;
        /// Try the opposite side for above or below placement.
        const FLIP_Y = 1 << 1;
        /// Shift the layer horizontally into the viewport.
        const SLIDE_X = 1 << 2;
        /// Shift the layer vertically into the viewport.
        const SLIDE_Y = 1 << 3;
        /// Constrain the layer's width to the available viewport width.
        const RESIZE_X = 1 << 4;
        /// Constrain the layer's height to the available viewport height.
        const RESIZE_Y = 1 << 5;
    }
}

/// Positions measured popup content relative to an anchor rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Preferred side before overflow adjustments.
    pub side: PlacementSide,
    /// Preferred alignment along the attachment edge.
    pub align: PlacementAlign,
    /// Separation from the placement reference in logical pixels.
    pub gap: f32,
    /// Inset from the viewport edges in logical pixels.
    pub margin: f32,
    /// Permitted responses to overflow at the preferred position.
    pub adjustments: PlacementAdjustments,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            side: PlacementSide::Below,
            align: PlacementAlign::Start,
            gap: 0.0,
            margin: 0.0,
            adjustments: PlacementAdjustments::all(),
        }
    }
}

impl Placement {
    /// Returns the maximum width and height for an intrinsic popup in this viewport.
    pub fn max_size(self, viewport: Rect) -> [Option<f32>; 2] {
        geometry::legacy_max_size(self.adjustments, viewport, self.margin)
    }
}

/// Flips, slides, and limits a measured popup in the viewport coordinate space.
pub fn compute_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    placement: Placement,
) -> (Rect, PlacementSide) {
    let pipeline =
        PlacementPipeline::from_legacy_placement(placement, PlacementSize::empty(), false);
    let input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::Rect(anchor),
        viewport,
        size,
    );
    let plan = FloatingEngine::resolve(input, &pipeline);
    let size = geometry::cap_size(size, plan.constraints().max);
    FloatingEngine::finish(&plan, size)
        .placed()
        .map_or((Rect::default(), placement.side), |placed| {
            (placed.bounds, placed.side)
        })
}

impl UiTree {
    /// Returns the last settled placement on the layer's owning surface.
    pub fn layer_placement(&self, root: NodeId) -> Option<PlacedLayer> {
        self.layers.open_layer(root)?.placed
    }

    pub(crate) fn anchor_presents_on(&self, surface: NodeId, anchor: NodeId) -> bool {
        self.is_within(anchor, surface)
            || self.layers.surface(self.routed_root(anchor)) == Some(surface)
    }

    pub(crate) fn visible_anchor_bounds(&self, surface: NodeId, anchor: NodeId) -> Option<Rect> {
        if !self.anchor_presents_on(surface, anchor)
            || !self.is_available(anchor)
            || !self.is_available(surface)
        {
            return None;
        }
        self.visible_anchor_rect(
            anchor,
            self.bounds(anchor)?,
            self.placement_viewport(surface)?,
        )
    }

    /// Returns the logical viewport used for overlay placement on the surface.
    pub fn placement_viewport(&self, surface: NodeId) -> Option<Rect> {
        self.layout_view(surface)
            .map(|metrics| Rect::new(0.0, 0.0, metrics.size[0], metrics.size[1]))
            .or_else(|| self.bounds(surface))
    }

    pub(crate) fn record_layer_measurement(
        &mut self,
        root: NodeId,
        natural: [f32; 2],
        constraints: PlacementConstraints,
    ) {
        if let Some(entry) = self.layers.open_layer_mut(root) {
            entry.measured = Some(natural);
            entry.constraints = Some(constraints);
        }
    }

    // Select the side using the initial size once, then constrain a single final solve.
    pub(crate) fn layer_fit(&self, root: NodeId) -> Option<LayerFit> {
        if self.has_portal_overlay(root) {
            return None;
        }
        let entry = self.layers.open_layer(root)?;
        let natural = entry.measured?;
        let point_rtl = self.layout.direction(root).is_rtl();
        if self.portal_host(root).is_some() {
            let (viewport, anchor) = self.portal_placement(root)?;
            return LayerFit::resolve_geometry(
                entry.surface,
                entry.layer,
                viewport,
                natural,
                point_rtl,
                anchor.map(|(bounds, rtl)| AnchorGeometry::new(bounds, None, rtl)),
            )
            .map(|mut fit| {
                fit.plan.set_surface_projection(
                    self.portal_parent(root)
                        .and_then(|panel| self.world_homography(panel)),
                    self.placement_viewport(entry.surface),
                );
                fit
            });
        }
        let viewport = self.placement_viewport(entry.surface)?;
        let viewport = match self.layer_mount(root) {
            Some(owner) => viewport.intersection(self.mount_interaction_bounds(owner)?)?,
            None => viewport,
        };
        let mut fit = LayerFit::resolve(
            entry.surface,
            entry.layer,
            viewport,
            natural,
            point_rtl,
            |anchor| {
                self.anchor_presents_on(entry.surface, anchor)
                    .then_some(())?;
                let bounds = self.visual_bounds(anchor)?;
                let layout = self.bounds(anchor)?;
                let visible = self.visible_anchor_rect(anchor, layout, viewport);
                Some(AnchorGeometry::new(
                    bounds,
                    visible,
                    self.layout.direction(anchor).is_rtl(),
                ))
            },
        )?;
        fit.plan
            .set_surface_projection(None, self.placement_viewport(entry.surface));
        Some(fit)
    }

    pub(crate) fn layer_needs_fit(&self, root: NodeId, constraints: PlacementConstraints) -> bool {
        self.layers.open_layer(root).is_some_and(|entry| {
            entry
                .constraints
                .is_some_and(|previous| previous != constraints)
        })
    }

    pub(crate) fn publish_layer_fit(&mut self, root: NodeId, fit: LayerFit) -> bool {
        let Some(bounds) = self.bounds(root) else {
            return false;
        };
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return false;
        };
        entry.constraints = Some(fit.constraints);
        let outcome = fit.place([bounds.width, bounds.height]);
        if let Some(placed) = outcome.placed() {
            self.publish_overlay_placement(root, placed, placed.projection(bounds))
        } else {
            self.clear_overlay_placement(root);
            false
        }
    }

    pub(crate) fn publish_overlay_placement(
        &mut self,
        root: NodeId,
        placed: PlacedLayer,
        projection: LayerProjection,
    ) -> bool {
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return false;
        };
        let previous = entry.placed.replace(placed);
        self.set_layer_projection(root, Some(projection));
        if previous.map(|placed| (placed.side, placed.align)) != Some((placed.side, placed.align)) {
            for (key, value) in [
                ("data-side", placed.side.name()),
                ("data-align", placed.align.name()),
            ] {
                self.set_state_attr(root, AttrChannel::PLACEMENT, key, Some(value));
            }
        }
        if previous.is_none() {
            self.start_deferred_animation(root);
        }
        previous.map(|placed| placed.available_size) != Some(placed.available_size)
    }

    pub(crate) fn clear_overlay_placement(&mut self, root: NodeId) {
        let previous = self
            .layers
            .open_layer_mut(root)
            .and_then(|entry| entry.placed.take());
        self.set_layer_projection(root, None);
        if previous.is_some() {
            self.publish_placement_metrics_change();
            self.set_state_attr(root, AttrChannel::PLACEMENT, "data-side", None);
            self.set_state_attr(root, AttrChannel::PLACEMENT, "data-align", None);
            self.mark_dirty(root, DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y);
        }
    }

    pub(crate) fn refresh_layer_placements(&mut self) {
        self.retire_detached_layers(None);
        for index in 0..self.layers.len() {
            let (_, layer) = self.layers.entry(index);
            let root = layer.root;
            if let Some(fit) = self.layer_fit(root) {
                if self.layer_needs_fit(root, fit.constraints) {
                    self.mark_dirty(root, DirtyFlags::LAYOUT);
                } else if self.publish_layer_fit(root, fit) {
                    self.publish_placement_metrics_change();
                }
            }
        }
    }

    /// Reports whether an open layer is still waiting for its initial geometry.
    pub fn layer_waiting_for_placement(&self, root: NodeId) -> bool {
        self.layers.open_layer(root).is_some_and(|entry| {
            entry.layer.position().is_some()
                && entry.placed.is_none()
                && !self.pseudo_state(root).contains(PseudoState::EXITING)
        })
    }
}

impl LayerFit {
    pub(crate) fn resolve(
        surface: NodeId,
        layer: Layer,
        viewport: Rect,
        natural: [f32; 2],
        point_rtl: bool,
        anchor_geometry: impl FnOnce(NodeId) -> Option<AnchorGeometry>,
    ) -> Option<Self> {
        let anchor = match layer.position()?.0 {
            PlacementTarget::Anchor(anchor) => Some(anchor_geometry(anchor)?),
            _ => None,
        };
        Self::resolve_geometry(surface, layer, viewport, natural, point_rtl, anchor)
    }

    fn resolve_geometry(
        surface: NodeId,
        layer: Layer,
        viewport: Rect,
        natural: [f32; 2],
        point_rtl: bool,
        anchor: Option<AnchorGeometry>,
    ) -> Option<Self> {
        let (target, rule) = layer.position()?;
        if anchor.is_none() && matches!(target, PlacementTarget::Anchor(_)) {
            return None;
        }
        let mut input = GeometryInput::new(surface, target, viewport, natural);
        if let Some(anchor) = &anchor {
            input.reference = Some(anchor.bounds);
            input.reference_layout_width = Some(anchor.unclipped_width);
            input.rtl = anchor.rtl;
        } else {
            input.rtl =
                matches!(target, PlacementTarget::Rect(_) | PlacementTarget::Point(_)) && point_rtl;
        }
        let anchored = anchor.is_some() || matches!(target, PlacementTarget::Rect(_));
        let pipeline =
            PlacementPipeline::from_legacy_placement(rule, layer.placement_size, anchored);
        let plan = FloatingEngine::resolve(input, &pipeline);
        Some(Self {
            constraints: plan.constraints(),
            plan,
        })
    }

    pub(crate) fn place(self, size: [f32; 2]) -> PlacementOutcome {
        FloatingEngine::finish(&self.plan, size)
    }
}

impl PlacedLayer {
    /// Placed border box in the popup's local positioning plane.
    pub fn local_bounds(self) -> Rect {
        self.local_bounds
    }

    /// Placed border box projected onto the surface, before the popup's own visual effects.
    pub fn surface_bounds(self) -> Rect {
        self.surface_bounds
    }

    /// Visibility against the reference clip, independent of surface viewport overflow.
    pub fn visibility(self) -> PlacementVisibility {
        self.visibility
    }

    /// Whether any part of the placed box exceeds the final surface viewport.
    pub fn overflowed_viewport(self) -> bool {
        self.overflowed_viewport
    }

    /// Whether local sizing constraints could be applied.
    pub fn fit_status(self) -> FitStatus {
        self.fit_status
    }

    /// Automatic animation pivot as fractions of the final local border box.
    pub fn transform_origin(self) -> [f32; 2] {
        self.transform_origin
    }

    pub(crate) fn projection(self, layout: Rect) -> LayerProjection {
        LayerProjection {
            offset: [
                geometry::saturated(self.local_bounds.x - layout.x),
                geometry::saturated(self.local_bounds.y - layout.y),
            ],
            origin: self.transform_origin(),
        }
    }
}
