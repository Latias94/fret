//! Pure geometry shared by layer placement and declarative portal overlays.

use fret_render::{Homography2d, Rect};

use super::{
    PlacedLayer, PlacementAdjustments, PlacementAlign, PlacementConstraints, PlacementPipeline,
    PlacementSide, PlacementSize, PlacementTarget,
    pipeline::{Fallback, Stage},
};
use crate::{
    NodeId,
    behaviors::{axis_overflow, finite, rect_axes},
    layout::{AnchorPlacement, ArrowLayout},
};

type Axes = [[f32; 2]; 2];
type FitAxes = [(usize, f64); 2];

/// Visibility against the reference clip. Neither flag changes placement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlacementVisibility {
    /// No part of the reference intersects its clip.
    pub reference_hidden: bool,
    /// No part of the popup intersects the reference clip.
    pub escaped: bool,
}

/// Result of converting a size request into popup-local measurement constraints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FitStatus {
    /// The caller can remeasure with the returned constraints.
    Applied,
    /// There are no local measurement constraints.
    #[default]
    Unconstrained,
    /// The collision axes cannot be converted to independent local reflow caps.
    UnsupportedProjection,
}

/// Geometry state for a floating layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlacementStatus {
    /// Reference geometry is not yet available.
    Pending,
    /// The requested box cannot be projected as a finite, front-facing rectangle.
    Unprojectable,
    /// Valid geometry, possibly overflowing the viewport.
    Placed(PlacedLayer),
}

/// Input to the pure geometry engine. No tree lookups or layout are performed.
#[derive(Debug, Clone, Copy)]
pub struct GeometryInput {
    /// Identity of the presenting surface.
    pub surface: NodeId,
    /// Reference identity or virtual geometry.
    pub target: PlacementTarget,
    /// Requested logical attachment unless supplied by a legacy or declarative adapter.
    pub placement: AnchorPlacement,
    /// Direction of the reference (or popup direction for a virtual reference).
    pub rtl: bool,
    /// Boundary in collision coordinates, before the pipeline's inset.
    pub viewport: Rect,
    /// Final viewport in surface coordinates. Defaults to the collision viewport.
    pub surface_viewport: Option<Rect>,
    /// Untranslated reference in collision space. Required for a live node target.
    pub reference: Option<Rect>,
    /// Visible reference slice if known more precisely than the rectangular clip.
    pub visible_reference: Option<Rect>,
    /// Reference clip in collision space. Defaults to the collision viewport.
    pub reference_clip: Option<Rect>,
    /// Unclipped reference width expressed in the popup's layout plane.
    pub reference_layout_width: Option<f32>,
    /// Natural border-box width and height in local layout units.
    pub natural_local: [f32; 2],
    /// Origin at which to sample the projected natural size and top-left vertex.
    pub local_origin: [f32; 2],
    /// Projects the popup's positioning plane into collision space. `None` means identity.
    pub local_to_collision: Option<Homography2d>,
    /// Extra projection if collisions are in panel space but presentation is on a surface.
    pub collision_to_surface: Option<Homography2d>,
}

impl GeometryInput {
    /// Starts an untransformed input with a bottom-start attachment.
    pub fn new(
        surface: NodeId,
        target: PlacementTarget,
        viewport: Rect,
        natural_local: [f32; 2],
    ) -> Self {
        Self {
            surface,
            target,
            placement: AnchorPlacement::BottomStart,
            rtl: false,
            viewport,
            surface_viewport: None,
            reference: None,
            visible_reference: None,
            reference_clip: None,
            reference_layout_width: None,
            natural_local,
            local_origin: [0.0; 2],
            local_to_collision: None,
            collision_to_surface: None,
        }
    }
}

/// Resolved attachment and constraints, ready for one final popup measurement.
#[derive(Debug, Clone, Copy)]
pub struct FitPlan {
    input: GeometryInput,
    pipeline: PlacementPipeline,
    inverse: Option<Homography2d>,
    reference: Option<Rect>,
    attachment: AnchorPlacement,
    available_size: [f32; 2],
    constraints: PlacementConstraints,
    fit_status: FitStatus,
    clipping: ReferenceClipping,
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ReferenceClipping {
    pub(super) empty: bool,
    pub(super) hidden: bool,
}

impl FitPlan {
    /// Resolved physical side. Finishing does not reconsider it after measurement.
    pub fn side(&self) -> PlacementSide {
        self.attachment.resolve_side_align(self.input.rtl).0
    }

    /// Resolved logical alignment. Legacy cross-axis flip is settled after measurement.
    pub fn align(&self) -> PlacementAlign {
        self.attachment.logical_align()
    }

    /// Available width and height in collision pixels, not local layout units.
    pub fn available_size(&self) -> [f32; 2] {
        self.available_size
    }

    /// Local measurement constraints.
    pub fn constraints(&self) -> PlacementConstraints {
        self.constraints
    }

    /// Whether the requested local fit constraints are supported.
    pub fn fit_status(&self) -> FitStatus {
        self.fit_status
    }
}

/// Final result of placing the measured border box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacementOutcome {
    /// Geometry state, including any settled layer.
    pub status: PlacementStatus,
}

impl PlacementOutcome {
    /// Returns valid geometry, including geometry that could not fit the viewport.
    pub fn placed(self) -> Option<PlacedLayer> {
        match self.status {
            PlacementStatus::Placed(placed) => Some(placed),
            _ => None,
        }
    }

    fn from_placed(placed: Option<PlacedLayer>) -> Self {
        Self {
            status: placed.map_or(PlacementStatus::Unprojectable, PlacementStatus::Placed),
        }
    }
}

/// Deterministic, allocation-free placement and viewport fitting.
#[derive(Debug)]
pub struct FloatingEngine;

impl FloatingEngine {
    pub(super) fn initial_constraints(
        input: &GeometryInput,
        pipeline: &PlacementPipeline,
        single_pass: bool,
    ) -> PlacementConstraints {
        let axes = measurement_axes(input);
        let view = inset(rect_axes(clean_rect(input.viewport)), pipeline.margin);
        let max = local_legacy_caps(pipeline.legacy, view, axes);
        let width = if single_pass && pipeline.size.contains(PlacementSize::MATCH_ANCHOR_WIDTH) {
            reference_width(input, axes).map(|width| width.min(max[0].unwrap_or(f32::MAX)))
        } else {
            None
        };
        PlacementConstraints { max, width }
    }

    /// Selects an attachment with the natural size and returns local measurement constraints.
    pub fn resolve(input: GeometryInput, pipeline: &PlacementPipeline) -> FitPlan {
        Self::resolve_with_clipping(input, pipeline, ReferenceClipping::default())
    }

    pub(super) fn resolve_with_clipping(
        mut input: GeometryInput,
        pipeline: &PlacementPipeline,
        clipping: ReferenceClipping,
    ) -> FitPlan {
        input.viewport = clean_rect(input.viewport);
        input.target = clean_target(input.target);
        input.natural_local = cap_size(input.natural_local, [None; 2]);
        let raw = reference_rect(&input);
        input.reference = raw;
        let view = inset(rect_axes(input.viewport), pipeline.margin);
        let mut attachment = pipeline.preferred.unwrap_or(input.placement);
        let legacy = pipeline.stages.contains(Stage::LEGACY);
        if pipeline.stages.contains(Stage::PHYSICAL_SIDE) {
            let (side, align) = attachment.resolve_side_align(false);
            attachment = AnchorPlacement::from_side_align(side, align, input.rtl);
        }
        let viewport_target = is_viewport_target(input.target);
        if viewport_target {
            attachment = AnchorPlacement::Bottom;
        }
        let [inline, block] = pipeline.reference_offset;
        let offset = [if input.rtl { -inline } else { inline }, block];
        let visible = raw.and_then(|raw| {
            if clipping.empty || clipping.hidden {
                return None;
            }
            input.visible_reference.map(clean_rect).or_else(|| {
                if legacy {
                    None
                } else {
                    let visible = overlap(raw, input.viewport)?;
                    match input.reference_clip {
                        Some(clip) => overlap(visible, clean_rect(clip)),
                        None => Some(visible),
                    }
                }
            })
        });
        let flip_reference = visible
            .or(raw)
            .map(|reference| translate(reference, offset));
        let reference = if pipeline.stages.contains(Stage::UNCLIPPED_ATTACHMENT) {
            raw.map(|reference| translate(reference, offset))
        } else {
            flip_reference
        };
        let fit_axes = measurement_axes(&input);
        let base = local_legacy_caps(pipeline.legacy, view, fit_axes);
        let natural = cap_size(input.natural_local, base);
        let inverse = input.local_to_collision.and_then(Homography2d::inverse);
        if !viewport_target
            && let Some(reference) = flip_reference
            && (pipeline.stages.contains(Stage::FLIP)
                || pipeline
                    .legacy
                    .intersects(PlacementAdjustments::FLIP_X | PlacementAdjustments::FLIP_Y))
            && let Some(sample) = PlacementSample::new(
                &input,
                inverse,
                natural,
                shift_view(view, pipeline),
                shifts(
                    pipeline,
                    attachment.resolve_side_align(input.rtl).0,
                    input.target,
                ),
            )
        {
            attachment = flip(attachment, input.rtl, reference, sample, view, pipeline);
        }
        let available_size = reference.map_or([0.0; 2], |reference| {
            available_space(reference, view, attachment, &input, pipeline)
        });
        let (constraints, fit_status) =
            measurement(&input, pipeline, attachment, available_size, base, fit_axes);
        FitPlan {
            input,
            pipeline: *pipeline,
            inverse,
            reference,
            attachment,
            available_size,
            constraints,
            fit_status,
            clipping,
        }
    }

    /// Positions the final, possibly remeasured border box without another main-axis flip.
    pub fn finish(plan: &FitPlan, measured_local: [f32; 2]) -> PlacementOutcome {
        let Some(reference) = plan.reference else {
            return PlacementOutcome {
                status: PlacementStatus::Pending,
            };
        };
        PlacementOutcome::from_placed(plan.place(reference, measured_local))
    }

    pub(crate) fn panel_start(inner: Rect, size: [f32; 2], rtl: bool) -> [f32; 2] {
        [
            if rtl {
                saturated(inner.x + inner.width - size[0])
            } else {
                inner.x
            },
            inner.y,
        ]
    }

    pub(crate) fn place_at_local_origin(
        input: GeometryInput,
        available_size: [f32; 2],
    ) -> PlacementOutcome {
        PlacementOutcome::from_placed((|| {
            let local = at(input.local_origin, input.natural_local);
            let transform = input.local_to_collision?;
            transform.inverse()?;
            let quad = project_box(transform, local)?;
            let surface_bounds = quad.bounds;
            Some(PlacedLayer {
                surface: input.surface,
                target: clean_target(input.target),
                anchor_point: [surface_bounds.x, surface_bounds.y],
                side: PlacementSide::Below,
                align: PlacementAlign::Start,
                arrow: None,
                available_size: cap_size(available_size, [None; 2]),
                bounds: surface_bounds,
                local_bounds: local,
                surface_bounds,
                visibility: PlacementVisibility::default(),
                overflowed_viewport: !quad.fits(clean_rect(input.viewport), PROJECTED_TOLERANCE),
                fit_status: FitStatus::Unconstrained,
                transform_origin: [0.5; 2],
            })
        })())
    }
}

impl FitPlan {
    fn place(&self, reference: Rect, measured: [f32; 2]) -> Option<PlacedLayer> {
        let Self {
            input, pipeline, ..
        } = self;
        let view = inset(rect_axes(input.viewport), pipeline.margin);
        let shift = shift_view(view, pipeline);
        let measured = cap_size(measured, [None; 2]);
        let base_side = self.side();
        let axes = shifts(pipeline, base_side, input.target);
        let sample = PlacementSample::new(input, self.inverse, measured, shift, axes)?;
        let size = sample.size;
        let placement = legacy_cross_flip(
            self.attachment,
            input.rtl,
            reference,
            sample,
            view,
            pipeline,
        );
        let (side, physical_align) = placement.resolve_side_align(input.rtl);
        let wanted = if is_viewport_target(input.target) {
            viewport_position(input, reference, size, pipeline)
        } else {
            position(placement, input.rtl, reference, size, pipeline)
        };
        let limits = ShiftLimits {
            axes,
            tether: pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR).then(|| {
                let ranges = sample
                    .projection
                    .and_then(|projection| projection.project(wanted, measured))
                    .map_or_else(
                        || rect_ranges(at(wanted, size)),
                        |(_, quad)| point_ranges(quad.corners),
                    );
                tether_ranges(reference, ranges)
            }),
        };
        let shifted = shift_origin(wanted, size, shift, limits);
        let (local, bounds, quad) = if let Some(projection) = sample.projection {
            let (local, quad) = projection.place(wanted, shifted, measured, shift, limits)?;
            (local, quad.bounds, Some(quad))
        } else {
            let local = at(shifted, measured);
            (local, local, None)
        };
        let surface_quad = match input.collision_to_surface {
            Some(transform) => {
                transform.inverse()?;
                let corners = quad.map_or_else(|| rect_corners(local), |quad| quad.corners);
                Some(ProjectedBox::project(transform, corners)?)
            }
            None => quad,
        };
        let surface_bounds = surface_quad.map_or(bounds, |quad| quad.bounds);
        let anchor_point =
            if !pipeline.stages.contains(Stage::LEGACY) || pipeline.stages.contains(Stage::ARROW) {
                attachment_point(reference, side, physical_align.fraction())
            } else {
                [reference.x, reference.y]
            };
        let arrow = pipeline.stages.contains(Stage::ARROW).then(|| {
            let aim = attachment_point(reference, side, 0.5);
            let facing = side.opposite();
            if let (Some(transform), Some(quad)) = (input.local_to_collision, quad) {
                projected_arrow(transform, quad, local, aim, facing, pipeline.arrow_padding)
            } else {
                let cross = 1 - side.axis();
                let [start, extent] = rect_axes(local)[cross];
                let offset = pad_arrow(aim[cross] - start, extent, pipeline.arrow_padding);
                ArrowLayout {
                    edge: facing,
                    offset,
                }
            }
        });
        let transform_origin = pivot(local, arrow, || {
            match (input.local_to_collision, self.inverse) {
                (Some(transform), Some(inverse)) => {
                    transform.unproject_with_inverse(inverse, anchor_point)
                }
                _ => Some(anchor_point),
            }
        });
        let visibility = if pipeline.stages.contains(Stage::HIDE) {
            let clip = reference_clip(input);
            PlacementVisibility {
                reference_hidden: self.clipping.empty
                    || self.clipping.hidden
                    || input
                        .reference
                        .is_none_or(|reference| overlap(reference, clip).is_none()),
                escaped: self.clipping.empty
                    || quad.map_or_else(
                        || overlap(bounds, clip).is_none(),
                        |quad| !quad.intersects(clip, local),
                    ),
            }
        } else {
            PlacementVisibility::default()
        };
        let viewport = clean_rect(input.surface_viewport.unwrap_or(input.viewport));
        Some(PlacedLayer {
            surface: input.surface,
            target: input.target,
            anchor_point,
            side,
            align: placement.logical_align(),
            arrow,
            available_size: self.available_size,
            bounds,
            local_bounds: local,
            surface_bounds,
            visibility,
            overflowed_viewport: !surface_quad.map_or_else(
                || within(surface_bounds, viewport, 0.0),
                |quad| quad.fits(viewport, PROJECTED_TOLERANCE),
            ),
            fit_status: self.fit_status,
            transform_origin,
        })
    }
}

fn reference_rect(input: &GeometryInput) -> Option<Rect> {
    let [x, y, width, height] = [
        input.viewport.x,
        input.viewport.y,
        input.viewport.width,
        input.viewport.height,
    ];
    input
        .reference
        .map(clean_rect)
        .or_else(|| match input.target {
            PlacementTarget::Anchor(_) => None,
            PlacementTarget::Rect(rect) => Some(rect),
            PlacementTarget::Point(point) => Some(at(point, [0.0; 2])),
            PlacementTarget::ViewportCenter => {
                Some(at([x + width * 0.5, y + height * 0.5], [0.0; 2]))
            }
            PlacementTarget::ViewportTop(top) => Some(at([x + width * 0.5, y + top], [0.0; 2])),
        })
}

fn reference_clip(input: &GeometryInput) -> Rect {
    clean_rect(input.reference_clip.unwrap_or(input.viewport))
}

fn is_viewport_target(target: PlacementTarget) -> bool {
    matches!(
        target,
        PlacementTarget::ViewportCenter | PlacementTarget::ViewportTop(_)
    )
}

fn clean_target(target: PlacementTarget) -> PlacementTarget {
    match target {
        PlacementTarget::Rect(rect) => PlacementTarget::Rect(clean_rect(rect)),
        PlacementTarget::Point(point) => PlacementTarget::Point(point.map(finite)),
        PlacementTarget::ViewportTop(top) => PlacementTarget::ViewportTop(finite(top)),
        _ => target,
    }
}

fn clean_rect(rect: Rect) -> Rect {
    at(
        [finite(rect.x), finite(rect.y)],
        cap_size([rect.width, rect.height], [None; 2]),
    )
}

fn at([x, y]: [f32; 2], [width, height]: [f32; 2]) -> Rect {
    let [x, y] = [x, y].map(saturated);
    let extent = |origin: f32, extent: f32| {
        if (origin + extent).is_finite() {
            extent
        } else {
            let finite_extent = f32::MAX - origin;
            if (origin + finite_extent).is_finite() {
                finite_extent
            } else {
                finite_extent.next_down()
            }
        }
    };
    Rect::new(x, y, extent(x, width), extent(y, height))
}

fn translate(rect: Rect, [dx, dy]: [f32; 2]) -> Rect {
    at([rect.x + dx, rect.y + dy], [rect.width, rect.height])
}

pub(super) fn saturated(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-f32::MAX, f32::MAX)
    }
}

pub(super) fn cap_size(size: [f32; 2], max: [Option<f32>; 2]) -> [f32; 2] {
    std::array::from_fn(|axis| {
        finite(size[axis])
            .max(0.0)
            .min(max[axis].unwrap_or(f32::MAX))
    })
}

fn inset(view: Axes, margin: f32) -> Axes {
    view.map(|[start, extent]| {
        let extent = f64::from(extent);
        let margin = f64::from(finite(margin)).clamp(0.0, extent * 0.5);
        [
            saturated((f64::from(start) + margin) as f32),
            (extent - 2.0 * margin) as f32,
        ]
    })
}

fn shift_view(view: Axes, pipeline: &PlacementPipeline) -> Rect {
    let [[x, width], [y, height]] = inset(view, pipeline.shift_padding);
    Rect::new(x, y, width, height)
}

pub(super) fn legacy_max_size(
    adjustments: PlacementAdjustments,
    viewport: Rect,
    margin: f32,
) -> [Option<f32>; 2] {
    local_legacy_caps(
        adjustments,
        inset(rect_axes(clean_rect(viewport)), margin),
        Some(IDENTITY_AXES),
    )
}

fn local_legacy_caps(
    adjustments: PlacementAdjustments,
    view: Axes,
    axes: Option<FitAxes>,
) -> [Option<f32>; 2] {
    axes.map_or([None; 2], |axes| {
        axes.map(|(collision_axis, scale)| {
            adjustments
                .contains(RESIZE_AXES[collision_axis])
                .then(|| local_length(view[collision_axis][1], scale))
        })
    })
}

fn cross_offset(side: PlacementSide, rtl: bool, pipeline: &PlacementPipeline) -> f32 {
    if side.axis() == 1 && rtl {
        -pipeline.offset[1]
    } else {
        pipeline.offset[1]
    }
}

fn position(
    placement: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    size: [f32; 2],
    pipeline: &PlacementPipeline,
) -> [f32; 2] {
    let (side, align) = placement.resolve_side_align(rtl);
    let main = side.axis();
    let cross = 1 - main;
    let axes = rect_axes(reference);
    let [start, span] = axes[main];
    let mut position = [0.0; 2];
    position[main] = if side.before() {
        start - size[main] - pipeline.offset[0]
    } else {
        start + span + pipeline.offset[0]
    };
    let [start, span] = axes[cross];
    position[cross] =
        start + (span - size[cross]) * align.fraction() + cross_offset(side, rtl, pipeline);
    position.map(saturated)
}

fn viewport_position(
    input: &GeometryInput,
    reference: Rect,
    size: [f32; 2],
    pipeline: &PlacementPipeline,
) -> [f32; 2] {
    let bias = if matches!(input.target, PlacementTarget::ViewportCenter) {
        0.5
    } else {
        0.0
    };
    let (main, cross) = if pipeline.stages.contains(Stage::OFFSET) {
        (
            pipeline.offset[0],
            cross_offset(PlacementSide::Below, input.rtl, pipeline),
        )
    } else {
        (0.0, 0.0)
    };
    [
        saturated(reference.x - size[0] * 0.5 + cross),
        saturated(reference.y - size[1] * bias + main),
    ]
}

fn flip(
    preferred: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    sample: PlacementSample,
    view: Axes,
    pipeline: &PlacementPipeline,
) -> AnchorPlacement {
    let (side, align) = preferred.resolve_side_align(rtl);
    let main = side.axis();
    let opposite = AnchorPlacement::from_side_align(side.opposite(), align, rtl);
    let score = |candidate: AnchorPlacement, axes| {
        let wanted = position(candidate, rtl, reference, sample.size, pipeline);
        sample.overflow(wanted, view, axes)
    };
    if pipeline.stages.contains(Stage::LEGACY) {
        let axes = std::array::from_fn(|axis| axis == main);
        return if pipeline
            .legacy
            .contains([PlacementAdjustments::FLIP_X, PlacementAdjustments::FLIP_Y][main])
            && score(opposite, axes) < score(preferred, axes)
        {
            opposite
        } else {
            preferred
        };
    }
    if !pipeline.stages.contains(Stage::FLIP) {
        return preferred;
    }
    let candidate_score = |candidate: AnchorPlacement| {
        let main = candidate.resolve_side_align(rtl).0.axis();
        score(
            candidate,
            std::array::from_fn(|axis| axis == main || pipeline.stages.contains(Stage::CROSS_FLIP)),
        )
    };
    let mut best = preferred;
    let mut best_score = candidate_score(preferred);
    let mut consider = |candidate| {
        if best_score > 0.0 {
            let score = candidate_score(candidate);
            if score < best_score {
                best = candidate;
                best_score = score;
            }
        }
    };
    match pipeline.fallback {
        Fallback::OppositeOnly => consider(opposite),
        Fallback::BestFit => {
            consider(opposite);
            for candidate in AnchorPlacement::ALL {
                consider(candidate);
            }
        }
        Fallback::Explicit(len) => pipeline.explicit_fallbacks(len).for_each(consider),
    }
    best
}

fn legacy_cross_flip(
    preferred: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    sample: PlacementSample,
    view: Axes,
    pipeline: &PlacementPipeline,
) -> AnchorPlacement {
    let (side, align) = preferred.resolve_side_align(rtl);
    let cross = 1 - side.axis();
    if !pipeline
        .legacy
        .contains([PlacementAdjustments::FLIP_X, PlacementAdjustments::FLIP_Y][cross])
        || align == PlacementAlign::Center
    {
        return preferred;
    }
    let mirrored = AnchorPlacement::from_side_align(side, align.mirrored(), rtl);
    let score = |candidate| {
        let wanted = position(candidate, rtl, reference, sample.size, pipeline);
        sample.overflow(wanted, view, std::array::from_fn(|axis| axis == cross))
    };
    if score(mirrored) < score(preferred) {
        mirrored
    } else {
        preferred
    }
}

fn shifts(pipeline: &PlacementPipeline, side: PlacementSide, target: PlacementTarget) -> [bool; 2] {
    if pipeline.stages.contains(Stage::LEGACY) {
        if is_viewport_target(target) {
            [true; 2]
        } else {
            [PlacementAdjustments::SLIDE_X, PlacementAdjustments::SLIDE_Y]
                .map(|flag| pipeline.legacy.contains(flag))
        }
    } else {
        std::array::from_fn(|axis| {
            pipeline.stages.contains(if axis == side.axis() {
                Stage::NORMAL_TO_EDGE
            } else {
                Stage::ALONG_EDGE
            })
        })
    }
}

#[derive(Clone, Copy)]
struct ShiftLimits {
    axes: [bool; 2],
    tether: Option<[Point; 2]>,
}

fn tether_ranges(reference: Rect, wanted: [Point; 2]) -> [Point; 2] {
    let anchor = rect_ranges(reference);
    std::array::from_fn(|axis| {
        [
            anchor[axis][0].min(wanted[axis][1]),
            anchor[axis][1].max(wanted[axis][0]),
        ]
    })
}

fn shift_origin(wanted: [f32; 2], size: [f32; 2], view: Rect, limits: ShiftLimits) -> [f32; 2] {
    let boundary = rect_axes(view);
    std::array::from_fn(|axis| {
        if !limits.axes[axis] {
            return wanted[axis];
        }
        let [low, span] = boundary[axis];
        let shifted = wanted[axis].clamp(low, saturated(low + (span - size[axis]).max(0.0)));
        if let Some(tether) = limits.tether {
            let [start, end] = tether[axis];
            shifted.clamp(
                saturated((start - f64::from(size[axis])) as f32).min(wanted[axis]),
                saturated(end as f32).max(wanted[axis]),
            )
        } else {
            shifted
        }
    })
}

fn available_space(
    reference: Rect,
    view: Axes,
    placement: AnchorPlacement,
    input: &GeometryInput,
    pipeline: &PlacementPipeline,
) -> [f32; 2] {
    let (side, align) = placement.resolve_side_align(input.rtl);
    let main = side.axis();
    let cross = 1 - main;
    let axes = rect_axes(reference);
    let shift = shifts(pipeline, side, input.target);
    let boundary = if pipeline.stages.contains(Stage::LEGACY) {
        view
    } else {
        rect_axes(shift_view(view, pipeline))
    };
    let [start, span] = if shift[main] {
        boundary[main]
    } else {
        view[main]
    };
    let [anchor_start, anchor_span] = axes[main];
    let main_extent = match input.target {
        PlacementTarget::ViewportCenter => span,
        PlacementTarget::ViewportTop(_) => {
            let offset = if pipeline.stages.contains(Stage::OFFSET) {
                pipeline.offset[0]
            } else {
                0.0
            };
            start + span - (anchor_start + offset).max(start)
        }
        _ if side.before() => anchor_start - start - pipeline.offset[0],
        _ => start + span - anchor_start - anchor_span - pipeline.offset[0],
    };
    let mut available = view.map(|axis| axis[1]);
    available[main] = saturated(main_extent).clamp(0.0, span);
    if !pipeline.stages.contains(Stage::LEGACY) {
        let [start, span] = if shift[cross] {
            boundary[cross]
        } else {
            view[cross]
        };
        let [anchor_start, anchor_span] = axes[cross];
        let fraction = align.fraction();
        let attachment =
            anchor_start + anchor_span * fraction + cross_offset(side, input.rtl, pipeline);
        let tether_reaches_boundary =
            anchor_start <= start + span && anchor_start + anchor_span >= start;
        available[cross] = if shift[cross]
            && (!pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR) || tether_reaches_boundary)
        {
            span
        } else if attachment < start || attachment > start + span {
            0.0
        } else {
            let before = if fraction > 0.0 {
                (attachment - start) / fraction
            } else {
                span
            };
            let after = if fraction < 1.0 {
                (start + span - attachment) / (1.0 - fraction)
            } else {
                span
            };
            saturated(before.min(after)).clamp(0.0, span)
        };
    }
    available
}

fn measurement(
    input: &GeometryInput,
    pipeline: &PlacementPipeline,
    placement: AnchorPlacement,
    available: [f32; 2],
    base: [Option<f32>; 2],
    axes: Option<FitAxes>,
) -> (PlacementConstraints, FitStatus) {
    use PlacementSize as Size;
    let size = pipeline.size;
    let main = placement.resolve_side_align(input.rtl).0.axis();
    let mut max = base;
    if let Some(axes) = axes {
        for (local_axis, (collision_axis, scale)) in axes.into_iter().enumerate() {
            let flag = if collision_axis == main {
                Size::FIT_AVAILABLE_MAIN
            } else {
                Size::FIT_AVAILABLE_CROSS
            };
            if size.contains(flag) {
                let cap = local_length(available[collision_axis], scale);
                max[local_axis] = Some(max[local_axis].map_or(cap, |base| base.min(cap)));
            }
        }
    }
    let width = reference_width(input, axes)
        .filter(|&width| {
            size.contains(Size::MATCH_ANCHOR_WIDTH)
                || size.contains(Size::MIN_ANCHOR_WIDTH) && input.natural_local[0] < width
        })
        .map(|width| width.min(max[0].unwrap_or(f32::MAX)));
    let status = if axes.is_none()
        && (size.intersects(Size::FIT_AVAILABLE_MAIN | Size::FIT_AVAILABLE_CROSS)
            || pipeline
                .legacy
                .intersects(PlacementAdjustments::RESIZE_X | PlacementAdjustments::RESIZE_Y))
    {
        FitStatus::UnsupportedProjection
    } else if width.is_some() || max != [None; 2] {
        FitStatus::Applied
    } else {
        FitStatus::Unconstrained
    };
    (PlacementConstraints { max, width }, status)
}

const IDENTITY_AXES: FitAxes = [(0, 1.0), (1, 1.0)];
const RESIZE_AXES: [PlacementAdjustments; 2] = [
    PlacementAdjustments::RESIZE_X,
    PlacementAdjustments::RESIZE_Y,
];

fn reference_width(input: &GeometryInput, axes: Option<FitAxes>) -> Option<f32> {
    input
        .reference_layout_width
        .map(|width| finite(width).max(0.0))
        .or_else(|| match input.target {
            PlacementTarget::Rect(rect) => collision_width_in_layout(rect.width, axes),
            _ => None,
        })
}

pub(super) fn measured_reference_width(input: &GeometryInput, width: f32) -> Option<f32> {
    collision_width_in_layout(width, measurement_axes(input))
}

fn collision_width_in_layout(width: f32, axes: Option<FitAxes>) -> Option<f32> {
    let [(0, scale), _] = axes? else {
        return None;
    };
    Some(local_length(finite(width).max(0.0), scale))
}

fn local_length(length: f32, scale: f64) -> f32 {
    saturated((f64::from(length) / scale) as f32)
}

fn measurement_axes(input: &GeometryInput) -> Option<FitAxes> {
    input
        .local_to_collision
        .map_or(Some(IDENTITY_AXES), fit_axes)
}

fn fit_axes(transform: Homography2d) -> Option<FitAxes> {
    let [x, y, offset] = transform.0.map(|column| column.map(f64::from));
    if x[2] != 0.0 || y[2] != 0.0 || offset[2] <= NEAR_W {
        return None;
    }
    let classify = |[x, y, _]: [f64; 3]| {
        let (axis, scale, noise) = if x.abs() > y.abs() {
            (0, x.abs(), y.abs())
        } else {
            (1, y.abs(), x.abs())
        };
        (scale > 0.0 && noise <= scale * f64::from(f32::EPSILON) * 0.5)
            .then_some((axis, scale / offset[2]))
    };
    let axes = [classify(x)?, classify(y)?];
    (axes[0].0 != axes[1].0 && axes.iter().all(|axis| axis.1.is_finite() && axis.1 > 0.0))
        .then_some(axes)
}

pub(super) fn overlap(subject: Rect, clip: Rect) -> Option<Rect> {
    let subject_axes = rect_axes(subject);
    let clip_axes = rect_axes(clip);
    let closed = subject.width == 0.0 || subject.height == 0.0;
    let spans = std::array::from_fn::<_, 2, _>(|axis| {
        let [start, len] = subject_axes[axis].map(f64::from);
        let [clip_start, clip_len] = clip_axes[axis].map(f64::from);
        let low = start.max(clip_start);
        let high = (start + len).min(clip_start + clip_len);
        let intersects = if closed { high >= low } else { high > low };
        intersects.then_some([low as f32, (high - low) as f32])
    });
    let [x, width] = spans[0]?;
    let [y, height] = spans[1]?;
    Some(Rect::new(x, y, width, height))
}

fn within(bounds: Rect, viewport: Rect, tolerance: f64) -> bool {
    rect_axes(bounds)
        .into_iter()
        .zip(rect_axes(viewport))
        .all(|(bounds, viewport)| {
            let [start, len] = bounds.map(f64::from);
            let [low, span] = viewport.map(f64::from);
            start >= low - tolerance && start + len <= low + span + tolerance
        })
}

fn attachment_point(reference: Rect, side: PlacementSide, fraction: f32) -> [f32; 2] {
    let axes = rect_axes(reference);
    let main = side.axis();
    std::array::from_fn(|axis| {
        let [start, extent] = axes[axis];
        let fraction = if axis != main {
            fraction
        } else if side.before() {
            0.0
        } else {
            1.0
        };
        saturated(start + extent * fraction)
    })
}

fn pivot(
    local: Rect,
    arrow: Option<ArrowLayout>,
    anchor: impl FnOnce() -> Option<[f32; 2]>,
) -> [f32; 2] {
    let axes = rect_axes(local);
    let offset = if let Some(arrow) = arrow {
        let main = arrow.edge.axis();
        let mut point = [arrow.offset; 2];
        point[main] = if arrow.edge.before() {
            0.0
        } else {
            axes[main][1]
        };
        point
    } else if let Some(anchor) = anchor() {
        std::array::from_fn(|axis| saturated(anchor[axis] - axes[axis][0]))
    } else {
        return [0.5; 2];
    };
    std::array::from_fn(|axis| {
        let extent = axes[axis][1];
        if extent > 0.0 {
            saturated(offset[axis] / extent).clamp(0.0, 1.0)
        } else {
            0.5
        }
    })
}

fn pad_arrow(offset: f32, extent: f32, padding: f32) -> f32 {
    let extent = f64::from(extent);
    let padding = f64::from(padding).min(extent * 0.5);
    f64::from(saturated(offset)).clamp(padding, extent - padding) as f32
}

const NEAR_W: f64 = 1.0e-4_f32 as f64;
const PROJECTED_TOLERANCE: f64 = 1.0e-3;

type Point = [f64; 2];

#[derive(Debug, Clone, Copy)]
struct ProjectedBox {
    bounds: Rect,
    corners: [Point; 4],
}

fn quad_corners([left, top]: Point, [right, bottom]: Point) -> [Point; 4] {
    [[left, top], [right, top], [right, bottom], [left, bottom]]
}

fn rect_corners(rect: Rect) -> [Point; 4] {
    quad_corners(
        [rect.x, rect.y].map(f64::from),
        [rect.x + rect.width, rect.y + rect.height].map(f64::from),
    )
}

fn rect_ranges(rect: Rect) -> [Point; 2] {
    rect_axes(rect).map(|axis| {
        let [start, extent] = axis.map(f64::from);
        [start, start + extent]
    })
}

fn range(values: impl Iterator<Item = f64>) -> Point {
    values.fold([f64::INFINITY, f64::NEG_INFINITY], |[min, max], value| {
        [min.min(value), max.max(value)]
    })
}

fn point_ranges(points: [Point; 4]) -> [Point; 2] {
    std::array::from_fn(|axis| range(points.iter().map(|point| point[axis])))
}

fn float_down(value: f64, strict: bool) -> f32 {
    let rounded = value as f32;
    if f64::from(rounded) > value || strict && f64::from(rounded) == value {
        rounded.next_down()
    } else {
        rounded
    }
}

fn float_up(value: f64, strict: bool) -> f32 {
    -float_down(-value, strict)
}

fn enclosing_range([min, max]: Point) -> Option<[f32; 2]> {
    let start = float_down(min, false);
    let end = float_up(max, false);
    let span = end - start;
    let span = if start + span < end {
        span.next_up()
    } else {
        span
    };
    (start.is_finite() && span.is_finite() && (start + span).is_finite()).then_some([start, span])
}

fn homography_rows(transform: Homography2d) -> [[f64; 3]; 3] {
    std::array::from_fn(|row| transform.0.map(|column| f64::from(column[row])))
}

impl ProjectedBox {
    fn project(transform: Homography2d, points: [Point; 4]) -> Option<Self> {
        let [x, y, w] = homography_rows(transform);
        let project = |point| {
            let depth = evaluate(w, point);
            if !depth.is_finite() || depth <= NEAR_W {
                return None;
            }
            let projected = [evaluate(x, point) / depth, evaluate(y, point) / depth];
            projected
                .into_iter()
                .all(f64::is_finite)
                .then_some(projected)
        };
        let [first, second, third, fourth] = points.map(project);
        let corners = [first?, second?, third?, fourth?];
        let [x, y] = point_ranges(corners).map(enclosing_range);
        let [x, width] = x?;
        let [y, height] = y?;
        Some(Self {
            bounds: Rect::new(x, y, width, height),
            corners,
        })
    }

    fn fits(&self, viewport: Rect, tolerance: f64) -> bool {
        point_ranges(self.corners)
            .into_iter()
            .zip(rect_ranges(viewport))
            .all(|([start, end], [low, high])| start >= low - tolerance && end <= high + tolerance)
    }

    fn respects_tether(&self, limits: ShiftLimits) -> bool {
        limits.tether.is_none_or(|tether| {
            point_ranges(self.corners)
                .into_iter()
                .zip(tether)
                .zip(limits.axes)
                .all(|(([start, end], [low, high]), free)| !free || start <= high && end >= low)
        })
    }

    fn intersects(&self, clip: Rect, local: Rect) -> bool {
        let closed = local.x + local.width == local.x || local.y + local.height == local.y;
        let overlaps = |[start, end]: Point, [low, high]: Point| {
            let start = start.max(low);
            let end = end.min(high);
            if closed { start <= end } else { start < end }
        };
        let clip = rect_ranges(clip);
        let on_rect_axes =
            |ranges: [Point; 2]| ranges.into_iter().zip(clip).all(|(a, b)| overlaps(a, b));
        if !on_rect_axes(rect_ranges(self.bounds)) || !on_rect_axes(point_ranges(self.corners)) {
            return false;
        }
        let [[left, right], [top, bottom]] = clip;
        let clip = quad_corners([left, top], [right, bottom]);
        (0..4).all(|index| {
            let start = self.corners[index];
            let end = self.corners[(index + 1) % 4];
            let normal = [end[1] - start[1], start[0] - end[0]];
            let projected_range = |points: [Point; 4]| {
                range(points.iter().map(|point| {
                    normal[0] * (point[0] - start[0]) + normal[1] * (point[1] - start[1])
                }))
            };
            normal == [0.0; 2] || overlaps(projected_range(self.corners), projected_range(clip))
        })
    }
}

fn project_box(transform: Homography2d, local: Rect) -> Option<ProjectedBox> {
    if local.width < 0.0 || local.height < 0.0 {
        return None;
    }
    ProjectedBox::project(transform, rect_corners(local))
}

fn project_at(
    transform: Homography2d,
    [x, y]: [f32; 2],
    [width, height]: [f32; 2],
) -> Option<(Rect, ProjectedBox)> {
    let local = Rect::new(x, y, width, height);
    Some((local, project_box(transform, local)?))
}

#[derive(Clone, Copy)]
struct PlacementSample {
    local_size: [f32; 2],
    size: [f32; 2],
    projection: Option<ProjectionSample>,
}

impl PlacementSample {
    fn new(
        input: &GeometryInput,
        inverse: Option<Homography2d>,
        size: [f32; 2],
        viewport: Rect,
        axes: [bool; 2],
    ) -> Option<Self> {
        let Some(transform) = input.local_to_collision else {
            return Some(Self {
                local_size: size,
                size,
                projection: None,
            });
        };
        let inverse = inverse?;
        let seed = input.local_origin;
        let (local, sample) = project_at(transform, seed, size).or_else(|| {
            if axes == [false; 2] {
                return None;
            }
            clamp_projective_rect(
                transform,
                seed,
                size,
                Some(viewport),
                ShiftLimits { axes, tether: None },
            )
        })?;
        Some(Self {
            local_size: size,
            size: [sample.bounds.width, sample.bounds.height],
            projection: Some(ProjectionSample {
                transform,
                inverse,
                seed: [local.x, local.y],
                corner_offset: [
                    sample.corners[0][0] - f64::from(sample.bounds.x),
                    sample.corners[0][1] - f64::from(sample.bounds.y),
                ],
            }),
        })
    }

    fn overflow(self, wanted: [f32; 2], view: Axes, axes: [bool; 2]) -> f64 {
        if let Some(projection) = self.projection {
            let Some((_, quad)) = projection.project(wanted, self.local_size) else {
                return f64::INFINITY;
            };
            point_ranges(quad.corners)
                .into_iter()
                .zip(view)
                .zip(axes)
                .filter(|(_, scored)| *scored)
                .map(|(([start, end], view), _)| {
                    let [low, span] = view.map(f64::from);
                    (low - start).max(0.0) + (end - (low + span)).max(0.0)
                })
                .sum()
        } else {
            (0..2)
                .filter(|&axis| axes[axis])
                .flat_map(|axis| axis_overflow(view[axis], [wanted[axis], self.size[axis]]))
                .map(f64::from)
                .sum()
        }
    }
}

#[derive(Clone, Copy)]
struct ProjectionSample {
    transform: Homography2d,
    inverse: Homography2d,
    seed: [f32; 2],
    corner_offset: Point,
}

impl ProjectionSample {
    fn origin(self, bounds_origin: [f32; 2]) -> Option<[f32; 2]> {
        let point = std::array::from_fn(|axis| {
            saturated((f64::from(bounds_origin[axis]) + self.corner_offset[axis]) as f32)
        });
        self.transform.unproject_with_inverse(self.inverse, point)
    }

    fn project(self, wanted: [f32; 2], size: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        project_at(self.transform, self.origin(wanted)?, size)
    }

    fn place(
        self,
        wanted: [f32; 2],
        shifted: [f32; 2],
        size: [f32; 2],
        viewport: Rect,
        limits: ShiftLimits,
    ) -> Option<(Rect, ProjectedBox)> {
        if limits.axes == [false; 2] {
            return self.project(wanted, size);
        }
        let unshifted = self.origin(wanted);
        let shifted = if shifted == wanted {
            unshifted
        } else {
            self.origin(shifted)
        };
        let origin = shifted.or(unshifted);
        let chosen = origin.unwrap_or(self.seed);
        let locked = unshifted.unwrap_or(self.seed);
        let desired = std::array::from_fn(|axis| {
            if limits.axes[axis] {
                chosen[axis]
            } else {
                locked[axis]
            }
        });
        let projected = origin
            .and_then(|_| project_at(self.transform, desired, size))
            .filter(|(_, quad)| quad.respects_tether(limits));
        if projected.is_some_and(|(_, quad)| quad.fits(viewport, 0.0)) {
            return projected;
        }
        clamp_projective_rect(self.transform, desired, size, Some(viewport), limits)
            .or(projected)
            .or_else(|| {
                if limits.tether.is_some() {
                    clamp_projective_rect(self.transform, desired, size, None, limits)
                } else {
                    None
                }
            })
    }
}

fn projected_arrow(
    transform: Homography2d,
    quad: ProjectedBox,
    local: Rect,
    aim: [f32; 2],
    facing: PlacementSide,
    padding: f32,
) -> ArrowLayout {
    let [_, _, w] = homography_rows(transform);
    let aim = aim.map(f64::from);
    let (edge, [first, second], screen_fraction) = facing_edge(quad.corners, aim, facing);
    let local_corners = rect_corners(local);
    let [first_w, second_w] = [first, second].map(|index| evaluate(w, local_corners[index]));
    let numerator = screen_fraction * first_w;
    let local_fraction = numerator / (numerator + (1.0 - screen_fraction) * second_w);
    let extent = if edge.axis() == 1 {
        local.width
    } else {
        local.height
    };
    let offset = pad_arrow((local_fraction * f64::from(extent)) as f32, extent, padding);
    ArrowLayout { edge, offset }
}

fn facing_edge(
    corners: [Point; 4],
    aim: Point,
    facing: PlacementSide,
) -> (PlacementSide, [usize; 2], f64) {
    use PlacementSide::{Above, Below, Left, Right};
    let edges = [
        (Above, [0, 1]),
        (Right, [1, 2]),
        (Below, [3, 2]),
        (Left, [0, 3]),
    ];
    let delta = |a: Point, b: Point| [a[0] - b[0], a[1] - b[1]];
    let [dx, dy] = delta(corners[1], corners[0]);
    let [vx, vy] = delta(corners[3], corners[0]);
    let orientation = (dx * vy - dy * vx).signum();
    let direction = if facing.before() { -1.0 } else { 1.0 };
    let candidate = |(edge, [first, second]): (PlacementSide, [usize; 2])| {
        let start = corners[first];
        let end = corners[second];
        let [dx, dy] = delta(end, start);
        let fraction = segment_fraction(aim, start, end);
        let winding = if matches!(edge, Below | Left) {
            -orientation
        } else {
            orientation
        };
        let [nx, ny] = [dy * winding, -dx * winding];
        let [ax, ay] = delta(aim, start);
        let visible = nx * ax + ny * ay >= 0.0 && (nx != 0.0 || ny != 0.0);
        let alignment = if dx == 0.0 && dy == 0.0 {
            f64::NEG_INFINITY
        } else {
            direction * [nx, ny][facing.axis()] / dx.hypot(dy)
        };
        let distance = distance_squared(aim, interpolate(start, end, fraction));
        (
            (edge, [first, second], fraction),
            visible,
            distance,
            alignment,
        )
    };
    edges
        .into_iter()
        .map(candidate)
        .min_by(|left, right| {
            let (left_edge, left_visible, left_distance, left_alignment) = left;
            let (right_edge, right_visible, right_distance, right_alignment) = right;
            right_visible
                .cmp(left_visible)
                .then_with(|| {
                    if *left_visible && *right_visible {
                        left_distance.total_cmp(right_distance)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| right_alignment.total_cmp(left_alignment))
                .then_with(|| (right_edge.0 == facing).cmp(&(left_edge.0 == facing)))
        })
        .map_or((facing, [0, 1], 0.0), |(edge, _, _, _)| edge)
}

fn evaluate([du, dv, constant]: [f64; 3], [u, v]: Point) -> f64 {
    du * u + dv * v + constant
}

fn segment_fraction(point: Point, start: Point, end: Point) -> f64 {
    let delta = [end[0] - start[0], end[1] - start[1]];
    let length_squared = delta[0] * delta[0] + delta[1] * delta[1];
    if length_squared > 0.0 {
        (((point[0] - start[0]) * delta[0] + (point[1] - start[1]) * delta[1]) / length_squared)
            .clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn distance_squared(left: Point, right: Point) -> f64 {
    let [dx, dy] = [left[0] - right[0], left[1] - right[1]];
    dx * dx + dy * dy
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CornerSupport {
    Front,
    Inside,
    Tether,
}

#[derive(Clone, Copy)]
struct CornerPlane {
    row: [f64; 3],
    support: CornerSupport,
}

impl CornerPlane {
    const UNBOUNDED: Self = Self {
        row: [0.0; 3],
        support: CornerSupport::Inside,
    };

    fn endpoint(self, axis: usize) -> bool {
        match self.support {
            CornerSupport::Tether => self.row[axis] > 0.0,
            CornerSupport::Front | CornerSupport::Inside => self.row[axis] < 0.0,
        }
    }

    fn continuous(self, size: [f32; 2]) -> [f64; 3] {
        let offset = std::array::from_fn(|axis| {
            if self.endpoint(axis) {
                f64::from(size[axis])
            } else {
                0.0
            }
        });
        [self.row[0], self.row[1], evaluate(self.row, offset)]
    }
}

/// All-corner planes pick the least favorable corner. Tethering needs at least one
/// corner on each side of the reference interval and picks the most favorable one.
fn shift_planes(
    transform: Homography2d,
    viewport: Option<Rect>,
    limits: ShiftLimits,
) -> [CornerPlane; 9] {
    let [x, y, w] = homography_rows(transform);
    let coords = [x, y];
    let plane = |axis: usize, limit: f64, sign: f64, support| CornerPlane {
        row: std::array::from_fn(|column| sign * (coords[axis][column] - limit * w[column])),
        support,
    };
    let mut planes = [CornerPlane::UNBOUNDED; 9];
    planes[0] = CornerPlane {
        row: [w[0], w[1], w[2] - NEAR_W],
        support: CornerSupport::Front,
    };
    if let Some(viewport) = viewport {
        for (axis, [low, high]) in rect_ranges(viewport).into_iter().enumerate() {
            planes[1 + 2 * axis] = plane(axis, low, 1.0, CornerSupport::Inside);
            planes[2 + 2 * axis] = plane(axis, high, -1.0, CornerSupport::Inside);
        }
    }
    if let Some(tether) = limits.tether {
        for (axis, [low, high]) in tether.into_iter().enumerate() {
            if limits.axes[axis] {
                planes[5 + 2 * axis] = plane(axis, low, 1.0, CornerSupport::Tether);
                planes[6 + 2 * axis] = plane(axis, high, -1.0, CornerSupport::Tether);
            }
        }
    }
    planes
}

fn clamp_projective_rect(
    transform: Homography2d,
    wanted: [f32; 2],
    size: [f32; 2],
    viewport: Option<Rect>,
    limits: ShiftLimits,
) -> Option<(Rect, ProjectedBox)> {
    if !wanted.into_iter().all(f32::is_finite) {
        return None;
    }
    let fit = ProjectiveFit {
        transform,
        size,
        viewport,
        limits,
        planes: shift_planes(transform, viewport, limits),
    };
    if let Some(placed) = fit.verify(wanted) {
        return Some(placed);
    }
    match limits.axes {
        [false, false] => None,
        [true, false] => fit.on_line(0, wanted[1], wanted),
        [false, true] => fit.on_line(1, wanted[0], wanted),
        [true, true] => fit.on_plane(wanted),
    }
}

struct ProjectiveFit {
    transform: Homography2d,
    size: [f32; 2],
    viewport: Option<Rect>,
    limits: ShiftLimits,
    planes: [CornerPlane; 9],
}

impl ProjectiveFit {
    fn verify(&self, origin: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let (local, quad) = project_at(self.transform, origin, self.size)?;
        (self
            .viewport
            .is_none_or(|viewport| quad.fits(viewport, 0.0))
            && quad.respects_tether(self.limits))
        .then_some((local, quad))
    }

    fn on_plane(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let desired = wanted.map(f64::from);
        let planes = self.planes.map(|plane| plane.continuous(self.size));
        let finite = |point: &Point| point.iter().all(|value| value.abs() <= f64::from(f32::MAX));
        let feasible = |point: &Point| {
            finite(point)
                && planes.iter().all(|&plane @ [x, y, offset]| {
                    let error =
                        (x.abs() * point[0].abs() + y.abs() * point[1].abs() + offset.abs())
                            * (8.0 * f64::EPSILON);
                    evaluate(plane, *point) >= -error
                })
        };
        let center = std::iter::once(desired)
            .chain(support_points(&planes, desired))
            .filter(feasible)
            .min_by(|&left, &right| {
                distance_squared(left, desired).total_cmp(&distance_squared(right, desired))
            })
            .map_or(wanted, |point| point.map(|value| value as f32));
        self.verify(center)
            .or_else(|| self.scan_lines(center, wanted, 64))
            .or_else(|| {
                support_points(&planes, desired)
                    .filter(finite)
                    .filter_map(|point| self.scan_lines(point.map(|value| value as f32), wanted, 4))
                    .min_by(|(left, _), (right, _)| nearest_rect(left, right, desired))
            })
    }

    /// Probe representable slices on both axes so a thin feasible set can be followed
    /// tangentially instead of rounding both coordinates of the continuous optimum.
    fn scan_lines(
        &self,
        center: [f32; 2],
        wanted: [f32; 2],
        ulps: usize,
    ) -> Option<(Rect, ProjectedBox)> {
        let mut neighbors = center.map(|coordinate| [coordinate; 2]);
        for _ in 0..=ulps {
            let fit = neighbors
                .into_iter()
                .enumerate()
                .flat_map(|(fixed_axis, pair)| pair.map(|fixed| (1 - fixed_axis, fixed)))
                .filter_map(|(axis, fixed)| self.on_line(axis, fixed, wanted))
                .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted.map(f64::from)));
            if fit.is_some() {
                return fit;
            }
            neighbors = neighbors.map(|[low, high]| [low.next_down(), high.next_up()]);
        }
        None
    }

    /// Solve a 1D slice in two intervals: one for the origin and one for its rounded far
    /// endpoint. Both are monotonic, even when the endpoint ULP dwarfs the origin's ULP.
    fn on_line(&self, axis: usize, fixed: f32, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let other = 1 - axis;
        let fixed_end = fixed + self.size[other];
        if !fixed_end.is_finite() {
            return None;
        }
        let mut origin = [-f32::MAX, f32::MAX];
        let mut endpoint = origin;
        for plane in self.planes {
            let strict = plane.support == CornerSupport::Front;
            let fixed = if plane.endpoint(other) {
                fixed_end
            } else {
                fixed
            };
            let constant = plane.row[other] * f64::from(fixed) + plane.row[2];
            let normal = plane.row[axis];
            if normal == 0.0 {
                if constant < 0.0 || strict && constant == 0.0 {
                    return None;
                }
                continue;
            }
            let interval = if plane.endpoint(axis) {
                &mut endpoint
            } else {
                &mut origin
            };
            let bound = -constant / normal;
            if normal > 0.0 {
                interval[0] = interval[0].max(float_up(bound, strict));
            } else {
                interval[1] = interval[1].min(float_down(bound, strict));
            }
        }
        if endpoint[0] > endpoint[1] {
            return None;
        }
        let extent = f64::from(self.size[axis]);
        let low = f64::from(origin[0]).max(rounding_cut(endpoint[0], true) - extent);
        let high = f64::from(origin[1]).min(rounding_cut(endpoint[1], false) - extent);
        if low > high {
            return None;
        }
        let aim = f64::from(wanted[axis]);
        let nearest = aim.clamp(low, high) as f32;
        [nearest, nearest.next_down(), nearest.next_up()]
            .into_iter()
            .filter_map(|coordinate| {
                let mut point = [fixed; 2];
                point[axis] = coordinate;
                self.verify(point)
            })
            .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted.map(f64::from)))
    }
}

fn rounding_cut(value: f32, lower: bool) -> f64 {
    let adjacent = if lower {
        value.next_down()
    } else {
        value.next_up()
    };
    let wide = f64::from(value);
    if adjacent.is_finite() {
        wide.midpoint(f64::from(adjacent))
    } else {
        let inside = if lower {
            value.next_up()
        } else {
            value.next_down()
        };
        wide + (wide - f64::from(inside)) * 0.5
    }
}

fn nearest_rect(left: &Rect, right: &Rect, desired: Point) -> std::cmp::Ordering {
    let distance = |rect: &Rect| distance_squared([rect.x, rect.y].map(f64::from), desired);
    distance(left).total_cmp(&distance(right))
}

/// The closest continuous point lies on a single support line or at two lines' intersection.
fn support_points(planes: &[[f64; 3]], desired: Point) -> impl Iterator<Item = Point> + '_ {
    let feet = planes.iter().filter_map(move |&plane @ [x, y, _]| {
        let norm = x * x + y * y;
        (norm > 0.0).then(|| {
            let distance = evaluate(plane, desired) / norm;
            [desired[0] - distance * x, desired[1] - distance * y]
        })
    });
    let vertices = planes
        .iter()
        .enumerate()
        .flat_map(|(index, &[ax, ay, offset_a])| {
            planes[index + 1..]
                .iter()
                .filter_map(move |&[bx, by, offset_b]| {
                    let determinant = ax * by - ay * bx;
                    (determinant != 0.0).then(|| {
                        [
                            (ay * offset_b - by * offset_a) / determinant,
                            (bx * offset_a - ax * offset_b) / determinant,
                        ]
                    })
                })
        });
    feet.chain(vertices)
}

fn interpolate(start: Point, end: Point, fraction: f64) -> Point {
    let (start, end, fraction) = if fraction > 0.5 {
        (end, start, 1.0 - fraction)
    } else {
        (start, end, fraction)
    };
    std::array::from_fn(|axis| start[axis] + fraction * (end[axis] - start[axis]))
}
