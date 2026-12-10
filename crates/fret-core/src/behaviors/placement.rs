use bitflags::bitflags;
use fret_render::Rect;

use super::{Layer, axis_overflow, finite, rect_axes};
use crate::{
    AttrChannel, DirtyFlags, NodeId, PseudoState, UiTree,
    layout::{AnchorGeometry, ArrowLayout},
    tree::LayerProjection,
};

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
    /// Resolved alignment along the attachment edge.
    pub align: PlacementAlign,
    /// Arrow geometry when there is an anchor edge to point toward.
    pub arrow: Option<ArrowLayout>,
    /// Available width and height in logical pixels after accounting for the resolved side,
    /// viewport margin, and anchor gap.
    pub available_size: [f32; 2],
    /// The placed border box before visual motion and transforms.
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LayerFit {
    surface: NodeId,
    target: PlacementTarget,
    anchor: Rect,
    viewport: Rect,
    rule: Placement,
    side: PlacementSide,
    anchored: bool,
    rtl_alignment: bool,
    available_size: [f32; 2],
    pub(crate) constraints: PlacementConstraints,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlacementConstraints {
    pub(crate) max: [Option<f32>; 2],
    pub(crate) width: Option<f32>,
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

    fn mirrored(self) -> Self {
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
    fn inner_view(self, viewport: Rect) -> [[f32; 2]; 2] {
        rect_axes(viewport).map(|[start, extent]| {
            let extent = finite(extent).max(0.0);
            let margin = finite(self.margin).clamp(0.0, extent * 0.5);
            [finite(start) + margin, extent - 2.0 * margin]
        })
    }

    /// Returns the maximum width and height for an intrinsic popup in this viewport.
    pub fn max_size(self, viewport: Rect) -> [Option<f32>; 2] {
        let view = self.inner_view(viewport);
        let resize = [
            PlacementAdjustments::RESIZE_X,
            PlacementAdjustments::RESIZE_Y,
        ];
        std::array::from_fn(|axis| {
            self.adjustments
                .contains(resize[axis])
                .then_some(view[axis][1])
        })
    }
}

/// Flips, slides, and limits a measured popup in the viewport coordinate space.
pub fn compute_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    placement: Placement,
) -> (Rect, PlacementSide) {
    let max_size = placement.max_size(viewport);
    let size = std::array::from_fn(|axis| {
        finite(size[axis])
            .max(0.0)
            .min(max_size[axis].unwrap_or(f32::MAX))
    });
    let (bounds, side, _) = resolve_placement(anchor, size, viewport, placement);
    (bounds, side)
}

fn resolve_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    placement: Placement,
) -> (Rect, PlacementSide, PlacementAlign) {
    use PlacementAdjustments as A;
    let axis = placement.side.axis();
    let cross = 1 - axis;
    let anchor = rect_axes(anchor).map(|[start, extent]| [finite(start), finite(extent).max(0.0)]);
    let view = placement.inner_view(viewport);
    let [start, extent] = anchor[axis];
    let gap = finite(placement.gap);
    let (near, far) = (start - size[axis] - gap, start + extent + gap);
    let (mut at, other) = if placement.side.before() {
        (near, far)
    } else {
        (far, near)
    };
    let (mut side, flags) = (placement.side, placement.adjustments);
    let overflow = |i, start| {
        axis_overflow(view[i], [start, size[i]])
            .into_iter()
            .sum::<f32>()
    };
    let flip = [A::FLIP_X, A::FLIP_Y];
    if flags.contains(flip[axis]) && overflow(axis, other) < overflow(axis, at) {
        (at, side) = (other, side.opposite());
    }
    let [start, extent] = anchor[cross];
    let excess = extent - size[cross];
    let mut align = placement.align;
    let mut across = start + excess * align.fraction();
    if flags.contains(flip[cross]) && align != PlacementAlign::Center {
        let mirrored = start + excess * align.mirrored().fraction();
        if overflow(cross, mirrored) < overflow(cross, across) {
            across = mirrored;
            align = align.mirrored();
        }
    }
    let slide = [A::SLIDE_X, A::SLIDE_Y];
    let [x, y] = std::array::from_fn(|i| {
        let wanted = if i == axis { at } else { across };
        let [lo, span] = view[i];
        if flags.contains(slide[i]) {
            wanted.clamp(lo, lo + (span - size[i]).max(0.0))
        } else {
            wanted
        }
    });
    (Rect::new(x, y, size[0], size[1]), side, align)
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
            );
        }
        let viewport = self.placement_viewport(entry.surface)?;
        let viewport = match self.layer_mount(root) {
            Some(owner) => viewport.intersection(self.mount_interaction_bounds(owner)?)?,
            None => viewport,
        };
        LayerFit::resolve(
            entry.surface,
            entry.layer,
            viewport,
            natural,
            point_rtl,
            |anchor| {
                self.anchor_presents_on(entry.surface, anchor)
                    .then_some(())?;
                let bounds = self.visual_bounds(anchor)?;
                let visible = self.visible_anchor_rect(anchor, self.bounds(anchor)?, viewport);
                Some(AnchorGeometry::new(
                    bounds,
                    visible,
                    self.layout.direction(anchor).is_rtl(),
                ))
            },
        )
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
        let placed = fit.place([bounds.width, bounds.height]);
        self.publish_overlay_placement(root, placed, placed.projection(bounds))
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
        let (target, mut rule) = layer.position()?;
        let anchored = anchor.is_some();
        let rtl_alignment = rule.side.axis() == 1
            && anchor.as_ref().map_or_else(
                || matches!(target, PlacementTarget::Point(_)) && point_rtl,
                |anchor| anchor.rtl,
            );
        if rtl_alignment {
            rule.align = rule.align.mirrored();
        }
        let anchor_width = anchor.as_ref().map(|anchor| anchor.unclipped_width);
        let anchor = match (anchor, target) {
            (Some(anchor), _) => anchor.bounds,
            (None, PlacementTarget::Anchor(_)) => return None,
            (None, PlacementTarget::Point([x, y])) => Rect::new(x, y, 0.0, 0.0),
            (None, PlacementTarget::ViewportCenter) => Rect::new(
                viewport.x + viewport.width * 0.5,
                viewport.y + viewport.height * 0.5,
                0.0,
                0.0,
            ),
            (None, PlacementTarget::ViewportTop(top)) => Rect::new(
                viewport.x + viewport.width * 0.5,
                viewport.y + top,
                0.0,
                0.0,
            ),
        };
        let side = if matches!(
            target,
            PlacementTarget::ViewportCenter | PlacementTarget::ViewportTop(_)
        ) {
            PlacementSide::Below
        } else {
            compute_placement(anchor, natural, viewport, rule).1
        };
        let inner = rule.inner_view(viewport);
        let main = side.axis();
        let cross = 1 - main;
        let [start, span] = inner[main];
        let [anchor_start, anchor_span] = rect_axes(anchor)[main];
        let available_main = match target {
            PlacementTarget::ViewportCenter => span,
            PlacementTarget::ViewportTop(_) => start + span - anchor_start.max(start),
            _ if side.before() => anchor_start - start - finite(rule.gap),
            _ => start + span - anchor_start - anchor_span - finite(rule.gap),
        };
        let mut available_size = inner.map(|axis| axis[1]);
        available_size[main] = available_main.clamp(0.0, span);
        let mut constraints = PlacementConstraints::base(rule, viewport);
        let size = layer.placement_size;
        if size.contains(PlacementSize::FIT_AVAILABLE_MAIN) {
            constraints.max[main] = Some(available_size[main]);
        }
        if size.contains(PlacementSize::FIT_AVAILABLE_CROSS) {
            constraints.max[cross] = Some(available_size[cross]);
        }
        if let Some(width) = anchor_width
            && (size.contains(PlacementSize::MATCH_ANCHOR_WIDTH)
                || size.contains(PlacementSize::MIN_ANCHOR_WIDTH) && natural[0] < width)
        {
            constraints.width = Some(width.min(constraints.max[0].unwrap_or(f32::MAX)));
        }
        Some(Self {
            surface,
            target,
            anchor,
            viewport,
            rule,
            side,
            anchored,
            rtl_alignment,
            available_size,
            constraints,
        })
    }

    pub(crate) fn place(self, size: [f32; 2]) -> PlacedLayer {
        let size = size.map(|extent| finite(extent).max(0.0));
        let main = self.side.axis();
        let cross = 1 - main;
        let mut rule = self.rule;
        let (bounds, align) = match self.target {
            PlacementTarget::Anchor(_) | PlacementTarget::Point(_) => {
                rule.side = self.side;
                rule.adjustments
                    .remove([PlacementAdjustments::FLIP_X, PlacementAdjustments::FLIP_Y][main]);
                let (bounds, _, align) = resolve_placement(self.anchor, size, self.viewport, rule);
                (bounds, align)
            }
            PlacementTarget::ViewportCenter | PlacementTarget::ViewportTop(_) => {
                let [x, y] = [self.anchor.x, self.anchor.y];
                let top = if matches!(self.target, PlacementTarget::ViewportCenter) {
                    y - size[1] * 0.5
                } else {
                    y
                };
                let view = rule.inner_view(self.viewport);
                let wanted = [x - size[0] * 0.5, top];
                let [x, y] = std::array::from_fn(|axis| {
                    let [start, span] = view[axis];
                    wanted[axis].clamp(start, start + (span - size[axis]).max(0.0))
                });
                (Rect::new(x, y, size[0], size[1]), PlacementAlign::Center)
            }
        };
        let axes = rect_axes(self.anchor);
        let mut anchor_point = [self.anchor.x, self.anchor.y];
        let arrow = self.anchored.then(|| {
            if !self.side.before() {
                anchor_point[main] += axes[main][1];
            }
            let [start, span] = axes[cross];
            anchor_point[cross] += span * align.fraction();
            let [popup_start, popup_span] = rect_axes(bounds)[cross];
            let offset = (start + span * 0.5 - popup_start).clamp(0.0, popup_span);
            ArrowLayout {
                offset,
                edge: self.side.opposite(),
            }
        });
        PlacedLayer {
            surface: self.surface,
            target: self.target,
            anchor_point,
            side: self.side,
            align: if self.rtl_alignment {
                align.mirrored()
            } else {
                align
            },
            arrow,
            available_size: self.available_size,
            bounds,
        }
    }
}

impl PlacedLayer {
    pub(crate) fn projection(self, layout: Rect) -> LayerProjection {
        LayerProjection {
            offset: [self.bounds.x - layout.x, self.bounds.y - layout.y],
            origin: self.transform_origin(),
        }
    }

    fn transform_origin(self) -> [f32; 2] {
        let axes = rect_axes(self.bounds);
        let offset = if let Some(arrow) = self.arrow {
            let axis = arrow.edge.axis();
            let mut point = [arrow.offset; 2];
            point[axis] = if arrow.edge.before() {
                0.0
            } else {
                axes[axis][1]
            };
            point
        } else {
            std::array::from_fn(|axis| self.anchor_point[axis] - axes[axis][0])
        };
        std::array::from_fn(|axis| {
            let extent = axes[axis][1];
            if extent > 0.0 {
                finite(offset[axis] / extent).clamp(0.0, 1.0)
            } else {
                0.5
            }
        })
    }
}
