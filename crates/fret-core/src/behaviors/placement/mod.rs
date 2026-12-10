mod geometry;
mod pipeline;

use bitflags::bitflags;
use fret_render::Rect;

#[cfg(any(test, feature = "test-support"))]
use crate::layout::AnchorGeometry;

#[cfg(any(test, feature = "test-support"))]
use super::Layer;
use crate::{AttrChannel, DirtyFlags, NodeId, UiTree, layout::ArrowLayout, tree::LayerProjection};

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

#[cfg(any(test, feature = "test-support"))]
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
    #[cfg(any(test, feature = "test-support"))]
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
        match self.layers.open_layer(root)?.placement {
            PlacementStatus::Placed(placed) => Some(placed),
            _ => None,
        }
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

    /// Returns the current geometry state of a live presentation.
    pub fn placement_status(&self, root: NodeId) -> Option<PlacementStatus> {
        self.opening_id(root)?;
        let entry = self.layers.open_layer(root)?;
        if self.layers.is_positioned(root) {
            return Some(entry.placement);
        }
        let Some(viewport) = self.placement_viewport(entry.surface) else {
            return Some(PlacementStatus::Pending);
        };
        let bounds = self.local_bounds(root)?;
        let mut input = GeometryInput::new(
            entry.surface,
            PlacementTarget::Point([bounds.x, bounds.y]),
            viewport,
            [bounds.width, bounds.height],
        );
        input.local_to_collision = self.world_homography(root);
        Some(FloatingEngine::place_at_local_origin(input, [viewport.width, viewport.height]).status)
    }

    pub(crate) fn geometric_anchor(&self, root: NodeId) -> Option<NodeId> {
        self.layers.placement_dependencies(root)[2]
    }

    pub(crate) fn placement_measurement(&self, root: NodeId) -> Option<PlacementMeasurement> {
        self.layers.open_layer(root)?.measurement
    }

    pub(crate) fn record_layer_measurement(
        &mut self,
        root: NodeId,
        measurement: PlacementMeasurement,
    ) {
        if let Some(entry) = self.layers.open_layer_mut(root) {
            entry.measurement = Some(measurement);
        }
    }

    pub(crate) fn retain_detached_placement(&self, root: NodeId) -> bool {
        self.layers.open_layer(root).is_some_and(|entry| {
            entry.floating.is_none()
                && self.portal_parent(root).is_none()
                && !entry.layer.hide_when_detached
                && matches!(entry.placement, PlacementStatus::Placed(_))
                && self.geometric_anchor(root).is_some_and(|anchor| {
                    self.kind(anchor).is_some() && !self.anchor_presents_on(entry.surface, anchor)
                })
        })
    }

    pub(crate) fn layer_geometry(&self, root: NodeId) -> Option<LayerGeometry> {
        let entry = self.layers.open_layer(root)?;
        let surface = entry.surface;
        let layer = entry.layer;
        let portal = self.portal_positioning(root);
        let panel = portal.map(|(host, _, _)| host.panel());
        let overlay = portal.is_some_and(|(_, overlay, _)| overlay);
        let surface_view = self.placement_viewport(surface)?;
        let inner = if overlay {
            Some(self.local_content_bounds(panel?)?)
        } else {
            None
        };
        let viewport = if let Some(panel) = panel.filter(|_| !overlay) {
            let bounds = self.local_bounds(panel)?;
            Rect::new(0.0, 0.0, bounds.width, bounds.height)
        } else if let Some(mount) = self.layer_mount(root).filter(|&mount| mount != root) {
            surface_view.intersection(self.mount_interaction_bounds(mount)?)?
        } else {
            surface_view
        };
        let domain = self
            .portal_domain_hit(root)
            .filter(|_| entry.floating.is_none());
        let legacy = layer.position();
        let unanchored =
            overlay && entry.floating.is_none() && legacy.is_none() && domain.is_none();
        let target = entry
            .floating
            .map(|spec| spec.target)
            .or_else(|| legacy.map(|(target, _)| target))
            .unwrap_or(PlacementTarget::Point([0.0; 2]));
        let mut input = GeometryInput::new(surface, target, viewport, [0.0; 2]);
        input.surface_viewport = Some(surface_view);
        input.rtl = matches!(
            target,
            PlacementTarget::Anchor(_) | PlacementTarget::Point(_) | PlacementTarget::Rect(_)
        ) && self.resolved_layout_direction(root).is_rtl();
        let panel_projection = panel.and_then(|panel| self.world_homography(panel));
        if overlay {
            input.local_to_collision = panel_projection;
        } else {
            input.collision_to_surface = panel_projection;
        }
        let reference = if portal.is_some_and(|(_, _, legacy_reference)| legacy_reference)
            && entry.floating.is_none()
        {
            self.portal_placement(root)
                .and_then(|(_, anchor)| anchor)
                .map(|(rect, rtl)| (rect, rect.width, rtl))
        } else if let PlacementTarget::Anchor(anchor) = target {
            self.floating_anchor_geometry(
                surface,
                anchor,
                viewport,
                panel.filter(|_| !overlay),
                &mut input,
            )
        } else if let Some(hit) = domain.filter(|_| overlay) {
            hit.panel_rect().and_then(|rect| {
                let bounds = panel_projection?.bounds(rect)?;
                Some((
                    bounds,
                    rect.width,
                    self.resolved_layout_direction(panel?).is_rtl(),
                ))
            })
        } else {
            None
        };
        if let Some((bounds, width, rtl)) = reference {
            input.reference = Some(bounds);
            input.reference_layout_width = Some(width);
            input.rtl = rtl;
        }
        let anchor = self.geometric_anchor(root);
        let reference_required = anchor.is_some() || domain.is_some();
        let projectable = panel.is_none_or(|_| panel_projection.is_some())
            && (!reference_required || reference.is_some())
            && [panel, anchor]
                .into_iter()
                .flatten()
                .all(|node| self.placement_dependency_settled(node));
        let mut pipeline = if let Some(spec) = entry.floating {
            input.placement = spec.placement;
            spec.pipeline
                .for_floating(spec.placement, layer.placement_size)
        } else if let Some((target, rule)) = legacy {
            let anchored = reference_required || matches!(target, PlacementTarget::Rect(_));
            PlacementPipeline::from_legacy_placement(rule, layer.placement_size, anchored)
        } else {
            PlacementPipeline::default()
        };
        let allow_fit = entry
            .floating
            .map_or(!overlay, |spec| spec.allow_fit_remeasure);
        if !allow_fit {
            pipeline = pipeline.single_pass();
        }
        Some(LayerGeometry {
            input,
            pipeline,
            inner,
            unanchored,
            allow_fit,
            projectable,
            panel_rtl: panel.is_some_and(|panel| self.resolved_layout_direction(panel).is_rtl()),
        })
    }

    fn placement_dependency_settled(&self, node: NodeId) -> bool {
        let root = self.routed_root(node);
        !self.layers.is_positioned(root) || self.layer_placement(root).is_some()
    }

    fn floating_anchor_geometry(
        &self,
        surface: NodeId,
        anchor: NodeId,
        viewport: Rect,
        panel: Option<NodeId>,
        input: &mut GeometryInput,
    ) -> Option<(Rect, f32, bool)> {
        if !self.anchor_presents_on(surface, anchor) || !self.is_available(anchor) {
            return None;
        }
        let rtl = self.resolved_layout_direction(anchor).is_rtl();
        if let Some(panel) = panel {
            let bounds = self.local_bounds(anchor)?;
            let inverse = self.world_homography(panel)?.inverse()?;
            let to_panel = inverse.compose(self.world_homography(anchor)?);
            let bounds = to_panel.bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height))?;
            return Some((bounds, bounds.width, rtl));
        }
        let layout = self.bounds(anchor)?;
        let bounds = self.visual_bounds(anchor)?;
        input.visible_reference = self.visible_anchor_rect(anchor, layout, viewport);
        input.reference_clip = self.clip_in_surface(anchor);
        let width = if input.local_to_collision.is_some() {
            layout.width
        } else {
            bounds.width
        };
        Some((bounds, width, rtl))
    }

    pub(crate) fn settle_layer_geometry(
        &mut self,
        root: NodeId,
        geometry: Option<LayerGeometry>,
        plan: Option<FitPlan>,
        size: [f32; 2],
    ) -> bool {
        let Some(bounds) = self.local_bounds(root) else {
            return self.clear_overlay_placement(root, PlacementStatus::Unprojectable);
        };
        let placed = if let Some(plan) = plan {
            FloatingEngine::finish(&plan, size).placed()
        } else {
            geometry
                .filter(|geometry| geometry.unanchored)
                .and_then(|geometry| geometry.place_at_panel_start(size))
        };
        if let Some(placed) = placed {
            return self.publish_overlay_placement(root, placed, placed.projection(bounds));
        }
        self.clear_overlay_placement(root, PlacementStatus::Unprojectable)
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
        let previous =
            match std::mem::replace(&mut entry.placement, PlacementStatus::Placed(placed)) {
                PlacementStatus::Placed(previous) => Some(previous),
                _ => None,
            };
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

    pub(crate) fn clear_overlay_placement(
        &mut self,
        root: NodeId,
        status: PlacementStatus,
    ) -> bool {
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return false;
        };
        let modal = entry.layer.kind == super::LayerKind::Modal;
        let previous = std::mem::replace(&mut entry.placement, status);
        let fallback = if modal && status == PlacementStatus::Unprojectable {
            self.modal_placement_fallback(root)
        } else {
            None
        };
        self.set_layer_projection(root, fallback);
        if fallback.is_some() {
            self.start_deferred_animation(root);
        }
        if previous != status {
            self.set_state_attr(root, AttrChannel::PLACEMENT, "data-side", None);
            self.set_state_attr(root, AttrChannel::PLACEMENT, "data-align", None);
            self.mark_dirty(root, DirtyFlags::PAINT | DirtyFlags::HIT | DirtyFlags::A11Y);
        }
        matches!(previous, PlacementStatus::Placed(_))
    }

    fn modal_placement_fallback(&self, root: NodeId) -> Option<LayerProjection> {
        let panel = self.portal_parent(root)?;
        let inner = self.local_content_bounds(panel)?;
        let bounds = self.local_bounds(root)?;
        let position = [
            inner.x + (inner.width - bounds.width).max(0.0) * 0.5,
            inner.y + (inner.height - bounds.height).max(0.0) * 0.5,
        ];
        Some(LayerProjection {
            offset: [position[0] - bounds.x, position[1] - bounds.y],
            origin: [0.5; 2],
        })
    }

    /// Reports whether an open layer is still waiting for its first placement.
    pub fn layer_waiting_for_placement(&self, root: NodeId) -> bool {
        self.layers.is_positioned(root)
            && self.placement_status(root) == Some(PlacementStatus::Pending)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlacementMeasure {
    pub(crate) constraints: PlacementConstraints,
    pub(crate) overlay_size: Option<[f32; 2]>,
}

impl PlacementMeasure {
    pub(crate) const UNCONSTRAINED: Self = Self {
        constraints: PlacementConstraints {
            max: [None; 2],
            width: None,
        },
        overlay_size: None,
    };
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PlacementMeasurement {
    pub(crate) base: PlacementMeasure,
    pub(crate) natural: [f32; 2],
    pub(crate) applied: PlacementConstraints,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerGeometry {
    input: GeometryInput,
    pipeline: PlacementPipeline,
    inner: Option<Rect>,
    unanchored: bool,
    allow_fit: bool,
    projectable: bool,
    panel_rtl: bool,
}

impl LayerGeometry {
    pub(crate) fn base(self) -> PlacementMeasure {
        PlacementMeasure {
            constraints: FloatingEngine::initial_constraints(
                &self.input,
                &self.pipeline,
                !self.allow_fit,
            ),
            overlay_size: self.inner.map(|inner| [inner.width, inner.height]),
        }
    }

    pub(crate) fn plan(self, size: [f32; 2]) -> Option<FitPlan> {
        (self.projectable && !self.unanchored)
            .then(|| FloatingEngine::resolve(self.sized_input(size), &self.pipeline))
    }

    pub(crate) fn constraints(
        self,
        plan: Option<FitPlan>,
        base: PlacementMeasure,
    ) -> PlacementConstraints {
        if self.allow_fit {
            plan.map_or(base.constraints, |plan| plan.constraints())
        } else {
            base.constraints
        }
    }

    fn sized_input(self, size: [f32; 2]) -> GeometryInput {
        let mut input = self.input;
        input.natural_local = size;
        if let Some(inner) = self.inner {
            input.local_origin = FloatingEngine::panel_start(inner, size, self.panel_rtl);
        }
        input
    }

    fn place_at_panel_start(self, size: [f32; 2]) -> Option<PlacedLayer> {
        self.projectable.then_some(())?;
        let inner = self.inner?;
        let mut input = self.sized_input(size);
        input.target = PlacementTarget::Point(input.local_origin);
        FloatingEngine::place_at_local_origin(input, [inner.width, inner.height]).placed()
    }
}

#[cfg(any(test, feature = "test-support"))]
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
