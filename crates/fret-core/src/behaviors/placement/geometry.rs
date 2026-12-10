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

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn projection(self, layout: Rect) -> crate::tree::LayerProjection {
        self.placed().map_or(
            crate::tree::LayerProjection {
                offset: [0.0; 2],
                origin: [0.5; 2],
            },
            |placed| placed.projection(layout),
        )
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
        let max = legacy_max_size(pipeline.legacy, clean_rect(input.viewport), pipeline.margin);
        let width = if single_pass && pipeline.size.contains(PlacementSize::MATCH_ANCHOR_WIDTH) {
            reference_width(input).map(|width| width.min(max[0].unwrap_or(f32::MAX)))
        } else {
            None
        };
        PlacementConstraints { max, width }
    }

    /// Selects an attachment with the natural size and returns local measurement constraints.
    pub fn resolve(mut input: GeometryInput, pipeline: &PlacementPipeline) -> FitPlan {
        input.viewport = clean_rect(input.viewport);
        input.target = clean_target(input.target);
        input.natural_local = cap_size(input.natural_local, [None; 2]);
        let raw = reference_rect(&input);
        input.reference = raw;
        let view = inset(rect_axes(input.viewport), pipeline.margin);
        let mut attachment = pipeline.preferred.unwrap_or(input.placement);
        let legacy = pipeline.stages.contains(Stage::LEGACY);
        if legacy && attachment.resolve_side_align(false).0.axis() == 0 {
            input.rtl = false;
        }
        let viewport_target = is_viewport_target(input.target);
        if viewport_target {
            attachment = AnchorPlacement::Bottom;
        }
        let [inline, block] = pipeline.reference_offset;
        let offset = [if input.rtl { -inline } else { inline }, block];
        let visible = raw.and_then(|raw| {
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
        let base = legacy_max_size(pipeline.legacy, input.viewport, pipeline.margin);
        let natural = cap_size(input.natural_local, base);
        let inverse = input.local_to_collision.and_then(Homography2d::inverse);
        let projected_size = match input.local_to_collision {
            Some(transform) if inverse.is_some() => sample_box(
                transform,
                input.local_origin,
                natural,
                shift_view(view, pipeline),
                pipeline,
            )
            .map(|(_, sample)| [sample.bounds.width, sample.bounds.height]),
            Some(_) => None,
            None => Some(natural),
        };
        if let (Some(reference), Some(size)) = (flip_reference, projected_size)
            && !viewport_target
        {
            attachment = flip(attachment, input.rtl, reference, size, view, pipeline);
        }
        let available_size = reference.map_or([0.0; 2], |reference| {
            available_space(reference, view, attachment, &input, pipeline)
        });
        let (constraints, fit_status) =
            measurement(&input, pipeline, attachment, available_size, base);
        FitPlan {
            input,
            pipeline: *pipeline,
            inverse,
            reference,
            attachment,
            available_size,
            constraints,
            fit_status,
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
            let surface_bounds = project_box(transform, local)?.bounds;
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
                overflowed_viewport: !within(
                    surface_bounds,
                    clean_rect(input.viewport),
                    PROJECTED_TOLERANCE,
                ),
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
        let projection = if let Some(transform) = input.local_to_collision {
            let inverse = self.inverse?;
            let (seed, sample) =
                sample_box(transform, input.local_origin, measured, shift, pipeline)?;
            Some((transform, inverse, seed, sample))
        } else {
            None
        };
        let size = projection.map_or(measured, |(_, _, _, sample)| {
            [sample.bounds.width, sample.bounds.height]
        });
        let placement =
            legacy_cross_flip(self.attachment, input.rtl, reference, size, view, pipeline);
        let (side, physical_align) = placement.resolve_side_align(input.rtl);
        let wanted = if is_viewport_target(input.target) {
            let bias = if matches!(input.target, PlacementTarget::ViewportCenter) {
                0.5
            } else {
                0.0
            };
            [
                saturated(reference.x - size[0] * 0.5),
                saturated(reference.y - size[1] * bias),
            ]
        } else {
            position(placement, input.rtl, reference, size, pipeline)
        };
        let axes = shifts(pipeline, side, input.target);
        let shifted = shift_origin(
            wanted,
            size,
            reference,
            shift,
            axes,
            pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR),
        );
        let (local, bounds, quad) = if let Some((transform, inverse, seed, sample)) = projection {
            let delta = [shifted[0] - sample.bounds.x, shifted[1] - sample.bounds.y];
            let point =
                std::array::from_fn(|axis| saturated(sample.corners[0][axis] + delta[axis]));
            let wanted = transform.unproject_with_inverse(inverse, point);
            let projected = wanted.and_then(|origin| {
                let local = at(origin, measured);
                Some((local, project_box(transform, local)?))
            });
            let fitted = if axes == [true; 2]
                && !pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR)
                && projected.is_none_or(|(_, quad)| !within(quad.bounds, shift, 0.0))
            {
                clamp_projective_rect(transform, wanted.unwrap_or(seed), measured, shift)
            } else {
                None
            };
            let (local, quad) = fitted.or(projected)?;
            (local, quad.bounds, Some(quad))
        } else {
            let local = at(shifted, measured);
            (local, local, None)
        };
        let surface_bounds = match input.collision_to_surface {
            Some(transform) => {
                transform.inverse()?;
                project_box(transform, bounds)?.bounds
            }
            None => bounds,
        };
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
                reference_hidden: input
                    .reference
                    .is_none_or(|reference| overlap(reference, clip).is_none()),
                escaped: overlap(bounds, clip).is_none(),
            }
        } else {
            PlacementVisibility::default()
        };
        let viewport = clean_rect(input.surface_viewport.unwrap_or(input.viewport));
        let tolerance = if projection.is_some() || input.collision_to_surface.is_some() {
            PROJECTED_TOLERANCE
        } else {
            0.0
        };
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
            overflowed_viewport: !within(surface_bounds, viewport, tolerance),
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
        let margin = finite(margin).clamp(0.0, extent * 0.5);
        [saturated(start + margin), extent - 2.0 * margin]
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
    let view = inset(rect_axes(clean_rect(viewport)), margin);
    let resize = [
        PlacementAdjustments::RESIZE_X,
        PlacementAdjustments::RESIZE_Y,
    ];
    std::array::from_fn(|axis| adjustments.contains(resize[axis]).then_some(view[axis][1]))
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

fn flip(
    preferred: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    size: [f32; 2],
    view: Axes,
    pipeline: &PlacementPipeline,
) -> AnchorPlacement {
    let (side, align) = preferred.resolve_side_align(rtl);
    let main = side.axis();
    let opposite = AnchorPlacement::from_side_align(side.opposite(), align, rtl);
    if pipeline.stages.contains(Stage::LEGACY) {
        return if pipeline
            .legacy
            .contains([PlacementAdjustments::FLIP_X, PlacementAdjustments::FLIP_Y][main])
            && overflow(main, opposite, rtl, reference, size, view, pipeline)
                < overflow(main, preferred, rtl, reference, size, view, pipeline)
        {
            opposite
        } else {
            preferred
        };
    }
    if !pipeline.stages.contains(Stage::FLIP) {
        return preferred;
    }
    let score = |candidate: AnchorPlacement| {
        let main = candidate.resolve_side_align(rtl).0.axis();
        let point = position(candidate, rtl, reference, size, pipeline);
        let cost = |axis: usize| {
            axis_overflow(view[axis], [point[axis], size[axis]])
                .map(f64::from)
                .into_iter()
                .sum::<f64>()
        };
        cost(main)
            + if pipeline.stages.contains(Stage::CROSS_FLIP) {
                cost(1 - main)
            } else {
                0.0
            }
    };
    let mut best = preferred;
    let mut best_score = score(preferred);
    let mut consider = |candidate| {
        if best_score > 0.0 {
            let score = score(candidate);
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

fn overflow(
    axis: usize,
    placement: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    size: [f32; 2],
    view: Axes,
    pipeline: &PlacementPipeline,
) -> f32 {
    let start = position(placement, rtl, reference, size, pipeline)[axis];
    axis_overflow(view[axis], [start, size[axis]])
        .into_iter()
        .sum()
}

fn legacy_cross_flip(
    preferred: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    size: [f32; 2],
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
    if overflow(cross, mirrored, rtl, reference, size, view, pipeline)
        < overflow(cross, preferred, rtl, reference, size, view, pipeline)
    {
        mirrored
    } else {
        preferred
    }
}

fn shifts(pipeline: &PlacementPipeline, side: PlacementSide, target: PlacementTarget) -> [bool; 2] {
    if is_viewport_target(target) {
        [true; 2]
    } else if pipeline.stages.contains(Stage::LEGACY) {
        [PlacementAdjustments::SLIDE_X, PlacementAdjustments::SLIDE_Y]
            .map(|flag| pipeline.legacy.contains(flag))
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

fn shift_origin(
    wanted: [f32; 2],
    size: [f32; 2],
    reference: Rect,
    view: Rect,
    axes: [bool; 2],
    tether: bool,
) -> [f32; 2] {
    let boundary = rect_axes(view);
    let anchor = rect_axes(reference);
    std::array::from_fn(|axis| {
        if !axes[axis] {
            return wanted[axis];
        }
        let [low, span] = boundary[axis];
        let shifted = wanted[axis].clamp(low, saturated(low + (span - size[axis]).max(0.0)));
        if tether {
            let [start, extent] = anchor[axis];
            shifted.clamp(
                saturated(start - size[axis]).min(wanted[axis]),
                saturated(start + extent).max(wanted[axis]),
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
        PlacementTarget::ViewportTop(_) => start + span - anchor_start.max(start),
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
) -> (PlacementConstraints, FitStatus) {
    use PlacementSize as Size;
    let size = pipeline.size;
    let main = placement.resolve_side_align(input.rtl).0.axis();
    let axes = input
        .local_to_collision
        .map_or(Some([(0, 1.0), (1, 1.0)]), fit_axes);
    let mut max = base;
    if let Some(axes) = axes {
        for (local_axis, (collision_axis, scale)) in axes.into_iter().enumerate() {
            let flag = if collision_axis == main {
                Size::FIT_AVAILABLE_MAIN
            } else {
                Size::FIT_AVAILABLE_CROSS
            };
            if size.contains(flag) {
                max[local_axis] = Some(saturated(
                    (f64::from(available[collision_axis]) / scale) as f32,
                ));
            }
        }
    }
    let width = reference_width(input)
        .filter(|&width| {
            size.contains(Size::MATCH_ANCHOR_WIDTH)
                || size.contains(Size::MIN_ANCHOR_WIDTH) && input.natural_local[0] < width
        })
        .map(|width| width.min(max[0].unwrap_or(f32::MAX)));
    let status = if size.intersects(Size::FIT_AVAILABLE_MAIN | Size::FIT_AVAILABLE_CROSS)
        && axes.is_none()
    {
        FitStatus::UnsupportedProjection
    } else if width.is_some() || max != [None; 2] {
        FitStatus::Applied
    } else {
        FitStatus::Unconstrained
    };
    (PlacementConstraints { max, width }, status)
}

fn reference_width(input: &GeometryInput) -> Option<f32> {
    input
        .reference_layout_width
        .or(match (input.target, input.local_to_collision) {
            (PlacementTarget::Rect(rect), None) => Some(rect.width),
            _ => None,
        })
        .map(|width| finite(width).max(0.0))
}

fn fit_axes(transform: Homography2d) -> Option<[(usize, f64); 2]> {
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

fn overlap(subject: Rect, clip: Rect) -> Option<Rect> {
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
    let padding = padding.min(extent * 0.5);
    saturated(offset).clamp(padding, extent - padding)
}

const NEAR_W: f64 = 1.0e-4_f32 as f64;
const PROJECTED_TOLERANCE: f64 = 1.0e-3;

type Point = [f64; 2];

#[derive(Debug, Clone, Copy)]
struct ProjectedBox {
    bounds: Rect,
    corners: [[f32; 2]; 4],
}

fn corners<Number: Copy + std::ops::Add<Output = Number>>(
    [left, top]: [Number; 2],
    [width, height]: [Number; 2],
) -> [[Number; 2]; 4] {
    let right = left + width;
    let bottom = top + height;
    [[left, top], [right, top], [right, bottom], [left, bottom]]
}

fn project_box(transform: Homography2d, local: Rect) -> Option<ProjectedBox> {
    let origin = [local.x, local.y];
    let size = [local.width, local.height];
    let w = transform.0.map(|column| f64::from(column[2]));
    if corners(origin.map(f64::from), size.map(f64::from))
        .into_iter()
        .any(|corner| {
            let depth = evaluate(w, corner);
            !depth.is_finite() || depth <= NEAR_W
        })
    {
        return None;
    }
    let [first, second, third, fourth] =
        corners(origin, size).map(|corner| transform.point(corner));
    let corners = [first?, second?, third?, fourth?];
    Some(ProjectedBox {
        bounds: transform.bounds(local)?,
        corners,
    })
}

fn sample_box(
    transform: Homography2d,
    seed: [f32; 2],
    size: [f32; 2],
    viewport: Rect,
    pipeline: &PlacementPipeline,
) -> Option<([f32; 2], ProjectedBox)> {
    if !seed.into_iter().all(f32::is_finite) {
        return None;
    }
    if let Some(sample) = project_box(transform, at(seed, size)) {
        Some((seed, sample))
    } else if pipeline
        .stages
        .contains(Stage::ALONG_EDGE | Stage::NORMAL_TO_EDGE)
        && !pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR)
    {
        let (local, sample) = clamp_projective_rect(transform, seed, size, viewport)?;
        Some(([local.x, local.y], sample))
    } else {
        None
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
    let matrix = transform.0.map(|column| column.map(f64::from));
    let [x, y, w] = std::array::from_fn(|row| matrix.map(|column| column[row]));
    let [width, height] = [local.width, local.height].map(f64::from);
    let origin = [local.x, local.y].map(f64::from);
    let center = [origin[0] + width * 0.5, origin[1] + height * 0.5];
    let center_w = evaluate(w, center);
    let dx: Point =
        std::array::from_fn(|axis| matrix[axis][0] * center_w - w[axis] * evaluate(x, center));
    let dy: Point =
        std::array::from_fn(|axis| matrix[axis][1] * center_w - w[axis] * evaluate(y, center));
    let orientation = (dx[0] * dy[1] - dx[1] * dy[0]).signum();
    let toward = if facing.before() {
        -orientation
    } else {
        orientation
    };
    let screen_axis = facing.axis();
    let normals = [[dy[1], -dx[1]], [-dy[0], dx[0]]];
    let scores = normals.map(|normal| toward * normal[screen_axis] / normal[0].hypot(normal[1]));
    let edge = if !scores.into_iter().all(f64::is_finite) {
        facing
    } else if scores[0].abs() > scores[1].abs() {
        if scores[0] >= 0.0 {
            PlacementSide::Right
        } else {
            PlacementSide::Left
        }
    } else if scores[1] >= 0.0 {
        PlacementSide::Below
    } else {
        PlacementSide::Above
    };
    let [first, second] = match edge {
        PlacementSide::Above => [0, 1],
        PlacementSide::Below => [3, 2],
        PlacementSide::Left => [0, 3],
        PlacementSide::Right => [1, 2],
    };
    let start = quad.corners[first].map(f64::from);
    let end = quad.corners[second].map(f64::from);
    let screen_fraction = segment_fraction(aim.map(f64::from), start, end);
    let local_corners = corners(origin, [width, height]);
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

/// Each projected corner supplies four viewport planes and one positive-depth plane.
/// The unknowns in all twenty inequalities are just the local origin's two coordinates.
fn clamp_projective_rect(
    transform: Homography2d,
    wanted: [f32; 2],
    size: [f32; 2],
    viewport: Rect,
) -> Option<(Rect, ProjectedBox)> {
    let [[left, width], [top, height]] = rect_axes(viewport).map(|axis| axis.map(f64::from));
    let [x, y, w]: [[f64; 3]; 3] =
        std::array::from_fn(|row| transform.0.map(|column| f64::from(column[row])));
    let subtract = |coord: [f64; 3], limit: f64, sign: f64| {
        std::array::from_fn(|axis| sign * (coord[axis] - limit * w[axis]))
    };
    let base = [
        [w[0], w[1], w[2] - NEAR_W.next_up()],
        subtract(x, left, 1.0),
        subtract(x, left + width, -1.0),
        subtract(y, top, 1.0),
        subtract(y, top + height, -1.0),
    ];
    let planes = corners([0.0; 2], size.map(f64::from))
        .map(|corner| base.map(|plane| [plane[0], plane[1], evaluate(plane, corner)]));
    let desired = wanted.map(f64::from);
    if planes
        .iter()
        .flatten()
        .all(|&plane| evaluate(plane, desired) >= 0.0)
        && let Some(fit) = verify_clamp(transform, wanted, size, viewport, 0.0)
    {
        return Some(fit);
    }

    let radius = wanted
        .into_iter()
        .chain(size)
        .map(f32::abs)
        .map(f64::from)
        .fold(1.0, f64::max)
        * 4.0;
    let clipped = closest_clipped_origin(&planes, desired, desired, radius);
    if let Some(candidate) =
        clipped.filter(|&candidate| distance_squared(candidate, desired) < radius * radius)
        && let Some(fit) = quantized_fit(transform, candidate, desired, size, viewport)
    {
        return Some(fit);
    }

    let supports: [[f64; 3]; 5] = std::array::from_fn(|index| {
        let mut support = base[index];
        support[2] = planes
            .iter()
            .map(|group| group[index][2])
            .fold(f64::INFINITY, f64::min);
        support
    });
    let witness = nearest_support_point(&supports, desired)?;
    let clipped = closest_clipped_origin(&planes, desired, witness, radius);
    clipped
        .and_then(|candidate| quantized_fit(transform, candidate, desired, size, viewport))
        .or_else(|| quantized_fit(transform, witness, desired, size, viewport))
}

fn closest_clipped_origin(
    planes: &[[[f64; 3]; 5]; 4],
    desired: Point,
    center: Point,
    radius: f64,
) -> Option<Point> {
    let [left, top] = center.map(|value| value - radius);
    let [right, bottom] = center.map(|value| value + radius);
    let mut polygon = OriginPolygon::default();
    for point in [[left, top], [right, top], [right, bottom], [left, bottom]] {
        polygon.push(point)?;
    }
    for &plane in planes.iter().flatten() {
        polygon = polygon.clip(plane)?;
    }
    if desired[0] >= left
        && desired[0] <= right
        && desired[1] >= top
        && desired[1] <= bottom
        && planes
            .iter()
            .flatten()
            .all(|&plane| evaluate(plane, desired) >= 0.0)
    {
        return Some(desired);
    }
    let points = polygon.points();
    let last = *points.last()?;
    nearest(
        desired,
        std::iter::once(last)
            .chain(points.iter().copied())
            .zip(points.iter().copied())
            .map(|(start, end)| {
                let fraction = segment_fraction(desired, start, end);
                interpolate(start, end, fraction)
            }),
    )
}

/// When the first search box is too small or ill-conditioned, find a nearby center
/// without a scale-dependent bound. The closest point lies on one support line or at
/// the intersection of two. Only the tightest of each set of four parallel planes matters.
fn nearest_support_point(planes: &[[f64; 3]; 5], desired: Point) -> Option<Point> {
    let feet = planes.iter().filter_map(|&plane @ [x, y, _]| {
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
    let feasible = |&point: &Point| {
        point
            .into_iter()
            .all(|value| value.is_finite() && value.abs() <= f64::from(f32::MAX))
            && planes.iter().all(|&plane @ [x, y, offset]| {
                let error = (x.abs() * point[0].abs() + y.abs() * point[1].abs() + offset.abs())
                    * (8.0 * f64::EPSILON);
                evaluate(plane, point) >= -error
            })
    };
    nearest(
        desired,
        std::iter::once(desired)
            .chain(feet)
            .chain(vertices)
            .filter(feasible),
    )
}

fn interpolate(start: Point, end: Point, fraction: f64) -> Point {
    let (start, end, fraction) = if fraction > 0.5 {
        (end, start, 1.0 - fraction)
    } else {
        (start, end, fraction)
    };
    std::array::from_fn(|axis| start[axis] + fraction * (end[axis] - start[axis]))
}

fn nearest(desired: Point, candidates: impl Iterator<Item = Point>) -> Option<Point> {
    candidates.min_by(|&left, &right| {
        distance_squared(left, desired).total_cmp(&distance_squared(right, desired))
    })
}

fn quantized_fit(
    transform: Homography2d,
    candidate: Point,
    desired: Point,
    size: [f32; 2],
    viewport: Rect,
) -> Option<(Rect, ProjectedBox)> {
    let origin = candidate.map(|value| value as f32);
    if let Some(fit) = verify_clamp(transform, origin, size, viewport, 0.0) {
        return Some(fit);
    }
    let nearest = |value: f32| [value.next_down(), value, value.next_up()];
    nearest(origin[0])
        .into_iter()
        .flat_map(|x| nearest(origin[1]).map(|y| [x, y]))
        .filter_map(|point| verify_clamp(transform, point, size, viewport, 0.0))
        .min_by(|(left, _), (right, _)| {
            let distance = |rect: &Rect| distance_squared([rect.x, rect.y].map(f64::from), desired);
            distance(left).total_cmp(&distance(right))
        })
        .or_else(|| verify_clamp(transform, origin, size, viewport, PROJECTED_TOLERANCE))
}

fn verify_clamp(
    transform: Homography2d,
    origin: [f32; 2],
    size: [f32; 2],
    viewport: Rect,
    tolerance: f64,
) -> Option<(Rect, ProjectedBox)> {
    if !origin.into_iter().all(f32::is_finite) {
        return None;
    }
    let local = at(origin, size);
    let quad = project_box(transform, local)?;
    (within(quad.bounds, viewport, tolerance)
        && quad
            .corners
            .into_iter()
            .all(|point| within(at(point, [0.0; 2]), viewport, tolerance)))
    .then_some((local, quad))
}

/// Convex clipping adds at most one vertex per plane, so 4 + 20 fits on the stack.
#[derive(Default)]
struct OriginPolygon {
    vertices: [Point; 32],
    count: usize,
}

impl OriginPolygon {
    fn points(&self) -> &[Point] {
        &self.vertices[..self.count]
    }

    fn push(&mut self, point: Point) -> Option<()> {
        if self.points().last() != Some(&point) {
            *self.vertices.get_mut(self.count)? = point;
            self.count += 1;
        }
        Some(())
    }

    fn clip(&self, plane: [f64; 3]) -> Option<Self> {
        let mut next = Self::default();
        let mut previous = *self.points().last()?;
        let mut distance = evaluate(plane, previous);
        for &point in self.points() {
            let next_distance = evaluate(plane, point);
            if (distance < 0.0) != (next_distance < 0.0) {
                next.push(interpolate(
                    previous,
                    point,
                    distance / (distance - next_distance),
                ))?;
            }
            if next_distance >= 0.0 {
                next.push(point)?;
            }
            previous = point;
            distance = next_distance;
        }
        if next.count > 1 && next.points().first() == next.points().last() {
            next.count -= 1;
        }
        (next.count > 0).then_some(next)
    }
}
