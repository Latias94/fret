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
    /// A requested collision-space constraint cannot be converted to local units.
    UnsupportedProjection,
}

/// Geometry state for a floating layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlacementStatus {
    /// Reference geometry is not yet available.
    Pending,
    /// The anchor's projection policy temporarily suppresses this opening.
    Hidden,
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
    computed_viewport: bool,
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
            let inverse = input.local_to_collision.and_then(Homography2d::inverse);
            reference_width(input, inverse).map(|width| width.min(max[0].unwrap_or(f32::MAX)))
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
        input.local_to_collision = input
            .local_to_collision
            .filter(|&transform| transform != Homography2d::IDENTITY);
        let computed_viewport = is_viewport_target(input.target) && input.reference.is_none();
        let computed_center =
            matches!(input.target, PlacementTarget::ViewportCenter) && input.reference.is_none();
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
        let unclipped = pipeline.stages.contains(Stage::UNCLIPPED_ATTACHMENT);
        let reference = if unclipped {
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
        let unclipped_or_full = unclipped || input.visible_reference.is_none() || visible.is_none();
        let computed_viewport = computed_viewport && unclipped_or_full;
        let computed_center = computed_center && unclipped_or_full;
        let available_size = reference.map_or([0.0; 2], |reference| {
            available_space(
                reference,
                view,
                attachment,
                &input,
                pipeline,
                computed_center,
            )
        });
        let (constraints, fit_status) = measurement(
            &input,
            pipeline,
            attachment,
            available_size,
            base,
            fit_axes,
            inverse,
        );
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
            computed_viewport,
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
        let attachment = if is_viewport_target(input.target) {
            Attachment {
                origin: viewport_position(input, reference, size, pipeline, self.computed_viewport),
                contacts: [None; 2],
            }
        } else {
            position(placement, input.rtl, reference, size, pipeline)
        };
        let limits = ShiftLimits {
            axes,
            tether: pipeline.stages.contains(Stage::LIMIT_TO_ANCHOR).then(|| {
                let ranges = sample
                    .projection
                    .and_then(|projection| projection.project(attachment, measured))
                    .map_or_else(
                        || rect_ranges(at(attachment.origin, size)),
                        |(_, quad)| point_ranges(quad.corners),
                    );
                tether_ranges(reference, ranges)
            }),
        };
        let shifted = shift_origin(attachment.origin, size, shift, limits);
        let (local, bounds, quad) = if let Some(projection) = sample.projection {
            let (local, quad) = projection.place(attachment, shifted, measured, shift, limits)?;
            (local, quad.bounds, Some(quad))
        } else {
            let local = at(shifted, measured);
            (local, local, None)
        };
        let surface_quad = match input.collision_to_surface {
            Some(transform) => {
                transform.inverse()?;
                if let Some(collision) = input.local_to_collision {
                    let [_, _, depth] = homography_rows(transform.compose(collision));
                    if !rect_corners(local)
                        .into_iter()
                        .all(|point| front_depth(depth, point).is_some())
                    {
                        return None;
                    }
                }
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
            projected_arrow(
                input.local_to_collision.unwrap_or(Homography2d::IDENTITY),
                quad.map_or_else(|| rect_corners(local), |quad| quad.corners),
                local,
                aim,
                side.opposite(),
                pipeline.arrow_padding,
            )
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

#[derive(Clone, Copy)]
struct Attachment {
    origin: [f32; 2],
    contacts: [Option<AxisContact>; 2],
}

impl Attachment {
    fn moved_to(self, origin: [f32; 2]) -> Self {
        let mut contacts = self.contacts;
        for (axis, contact) in contacts.iter_mut().enumerate() {
            if let Some(contact) = contact {
                contact.coordinate += f64::from(origin[axis]) - f64::from(self.origin[axis]);
            }
        }
        Self { origin, contacts }
    }
}

#[derive(Clone, Copy)]
struct AxisContact {
    align: PlacementAlign,
    coordinate: f64,
}

fn position(
    placement: AnchorPlacement,
    rtl: bool,
    reference: Rect,
    size: [f32; 2],
    pipeline: &PlacementPipeline,
) -> Attachment {
    let (side, align) = placement.resolve_side_align(rtl);
    let main = side.axis();
    let cross = 1 - main;
    let axes = rect_axes(reference);
    let [start, span] = axes[main];
    let mut position = [0.0; 2];
    let offset = f64::from(pipeline.offset[0]);
    let main_contact = if side.before() {
        AxisContact {
            align: PlacementAlign::End,
            coordinate: f64::from(start) - offset,
        }
    } else {
        AxisContact {
            align: PlacementAlign::Start,
            coordinate: f64::from(start) + f64::from(span) + offset,
        }
    };
    position[main] = if side.before() {
        start - size[main] - pipeline.offset[0]
    } else {
        start + span + pipeline.offset[0]
    };
    let [start, span] = axes[cross];
    let offset = cross_offset(side, rtl, pipeline);
    position[cross] = start + (span - size[cross]) * align.fraction() + offset;
    let mut contacts = [None; 2];
    contacts[main] = Some(main_contact);
    // The declarative AnchorPlacementSpec adapter retains its local-origin cross alignment.
    if !pipeline.stages.contains(Stage::UNCLIPPED_ATTACHMENT) {
        contacts[cross] = Some(AxisContact {
            align,
            coordinate: f64::from(start)
                + f64::from(span) * f64::from(align.fraction())
                + f64::from(offset),
        });
    }
    Attachment {
        origin: position.map(saturated),
        contacts,
    }
}

fn viewport_offset(rtl: bool, pipeline: &PlacementPipeline) -> [f32; 2] {
    if pipeline.stages.contains(Stage::OFFSET) {
        [
            cross_offset(PlacementSide::Below, rtl, pipeline),
            pipeline.offset[0],
        ]
    } else {
        [0.0; 2]
    }
}

fn viewport_position(
    input: &GeometryInput,
    reference: Rect,
    size: [f32; 2],
    pipeline: &PlacementPipeline,
    computed_viewport: bool,
) -> [f32; 2] {
    let [cross, main] = viewport_offset(input.rtl, pipeline);
    let [base_x, base_y] = if computed_viewport {
        let [inline, block] = pipeline.reference_offset;
        let ref_dx = f64::from(if input.rtl { -inline } else { inline });
        let ref_dy = f64::from(block);
        let [vx, vy, vw, vh] = [
            f64::from(input.viewport.x),
            f64::from(input.viewport.y),
            f64::from(input.viewport.width),
            f64::from(input.viewport.height),
        ];
        match input.target {
            PlacementTarget::ViewportCenter => [
                vx + (vw - f64::from(size[0])) * 0.5 + ref_dx,
                vy + (vh - f64::from(size[1])) * 0.5 + ref_dy,
            ],
            PlacementTarget::ViewportTop(top) => [
                vx + (vw - f64::from(size[0])) * 0.5 + ref_dx,
                vy + f64::from(top) + ref_dy,
            ],
            _ => [
                f64::from(reference.x) - f64::from(size[0]) * 0.5,
                f64::from(reference.y),
            ],
        }
    } else {
        let bias = if matches!(input.target, PlacementTarget::ViewportCenter) {
            0.5
        } else {
            0.0
        };
        [
            f64::from(reference.x) - f64::from(size[0]) * 0.5,
            f64::from(reference.y) - f64::from(size[1]) * bias,
        ]
    };
    [
        saturated((base_x + f64::from(cross)) as f32),
        saturated((base_y + f64::from(main)) as f32),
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
    computed_center: bool,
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
    if matches!(input.target, PlacementTarget::ViewportCenter) {
        let center = viewport_position(input, reference, [0.0; 2], pipeline, false);
        let [inline, block] = pipeline.reference_offset;
        let offset = [if input.rtl { -inline } else { inline }, block];
        let placement_offset = viewport_offset(input.rtl, pipeline);
        return std::array::from_fn(|axis| {
            if shift[axis] {
                boundary[axis][1]
            } else if computed_center {
                let offset = f64::from(offset[axis]) + f64::from(placement_offset[axis]);
                (f64::from(view[axis][1]) - 2.0 * offset.abs()).max(0.0) as f32
            } else {
                let [start, span] = view[axis].map(f64::from);
                let center = f64::from(center[axis]);
                (2.0 * (center - start).min(start + span - center)).max(0.0) as f32
            }
        });
    }
    let [start, span] = if shift[main] {
        boundary[main]
    } else {
        view[main]
    };
    let [anchor_start, anchor_span] = axes[main];
    let main_extent = match input.target {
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
    inverse: Option<Homography2d>,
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
    let needs_width = size.intersects(Size::MATCH_ANCHOR_WIDTH | Size::MIN_ANCHOR_WIDTH);
    let reference_width = needs_width
        .then(|| reference_width(input, inverse))
        .flatten();
    let width = reference_width
        .filter(|&width| {
            size.contains(Size::MATCH_ANCHOR_WIDTH)
                || size.contains(Size::MIN_ANCHOR_WIDTH) && input.natural_local[0] < width
        })
        .map(|width| width.min(max[0].unwrap_or(f32::MAX)));
    let unsupported_width = needs_width
        && reference_width.is_none()
        && input.local_to_collision.is_some()
        && matches!(
            input.target,
            PlacementTarget::Anchor(_) | PlacementTarget::Rect(_)
        )
        && input.reference.is_some();
    let status = if unsupported_width
        || axes.is_none()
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

fn reference_width(input: &GeometryInput, inverse: Option<Homography2d>) -> Option<f32> {
    input
        .reference_layout_width
        .map(|width| finite(width).max(0.0))
        .or_else(|| {
            let PlacementTarget::Rect(reference) = input.target else {
                return None;
            };
            let reference = clean_rect(reference);
            let Some(transform) = input.local_to_collision else {
                return Some(reference.width);
            };
            let [x, y, w] = homography_rows(inverse?);
            let [_, _, forward_w] = homography_rows(transform);
            let unproject = |point| {
                let depth = evaluate(w, point);
                let local = [evaluate(x, point) / depth, evaluate(y, point) / depth];
                (local.into_iter().all(f64::is_finite) && front_depth(forward_w, local).is_some())
                    .then_some(local)
            };
            let [left, right, ..] = rect_corners(reference);
            let width = (unproject(right)?[0] - unproject(left)?[0]).abs() as f32;
            (width.is_finite() && (width > 0.0 || reference.width == 0.0)).then_some(width)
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
    let [[left, right], [top, bottom]] = rect_ranges(rect);
    quad_corners([left, top], [right, bottom])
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

fn front_depth(row: [f64; 3], point: Point) -> Option<f64> {
    let depth = evaluate(row, point);
    (depth.is_finite() && depth > NEAR_W).then_some(depth)
}

impl ProjectedBox {
    fn project(transform: Homography2d, points: [Point; 4]) -> Option<Self> {
        let [x, y, w] = homography_rows(transform);
        let project = |point| {
            let depth = front_depth(w, point)?;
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

    fn overflow(&self, view: Axes, axes: [bool; 2]) -> f64 {
        point_ranges(self.corners)
            .into_iter()
            .zip(view)
            .zip(axes)
            .filter(|(_, scored)| *scored)
            .map(|(([start, end], view), _)| {
                let [low, span] = view.map(f64::from);
                (low - start).max(0.0) + (end - (low + span)).max(0.0)
            })
            .sum()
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
        let closed = rect_ranges(local).into_iter().any(|[min, max]| min == max);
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
        inverse?;
        let seed = input.local_origin;
        let (local, sample) = project_at(transform, seed, size).or_else(|| {
            if axes == [false; 2] {
                return None;
            }
            // Recover a size sample independently of the lock on the final attachment.
            let limits = ShiftLimits { axes, tether: None };
            ProjectiveFit::new(transform, size, Some(viewport), limits, None)
                .clamp(seed)
                .or_else(|| ProjectiveFit::new(transform, size, None, limits, None).clamp(seed))
        })?;
        Some(Self {
            local_size: size,
            size: [sample.bounds.width, sample.bounds.height],
            projection: Some(ProjectionSample {
                transform,
                seed: [local.x, local.y],
                corner_offset: [
                    sample.corners[0][0] - f64::from(sample.bounds.x),
                    sample.corners[0][1] - f64::from(sample.bounds.y),
                ],
            }),
        })
    }

    fn overflow(self, attachment: Attachment, view: Axes, axes: [bool; 2]) -> f64 {
        if let Some(projection) = self.projection {
            let Some((_, quad)) = projection.project(attachment, self.local_size) else {
                return f64::INFINITY;
            };
            quad.overflow(view, axes)
        } else {
            (0..2)
                .filter(|&axis| axes[axis])
                .flat_map(|axis| {
                    axis_overflow(view[axis], [attachment.origin[axis], self.size[axis]])
                })
                .map(f64::from)
                .sum()
        }
    }
}

#[derive(Clone, Copy)]
struct ProjectionSample {
    transform: Homography2d,
    seed: [f32; 2],
    corner_offset: Point,
}

impl ProjectionSample {
    fn sampled_coordinate(self, attachment: Attachment, axis: usize) -> f64 {
        f64::from(attachment.origin[axis]) + self.corner_offset[axis]
    }

    fn attached_origin(self, attachment: Attachment, size: [f32; 2]) -> Option<Point> {
        let rows = homography_rows(self.transform);
        let size = size.map(f64::from);
        let planes: [[f64; 3]; 2] = std::array::from_fn(|axis| {
            attachment.contacts[axis].map_or_else(
                || coordinate_plane(rows, axis, self.sampled_coordinate(attachment, axis)),
                |contact| contact.plane(rows, axis, size),
            )
        });
        if varies_in_depth(rows[2], size) {
            for (axis, contact) in attachment.contacts.into_iter().enumerate() {
                if let Some(contact) = contact
                    && contact.align == PlacementAlign::Center
                {
                    return self.centered_origin(
                        rows,
                        axis,
                        contact.coordinate,
                        size,
                        planes[1 - axis],
                    );
                }
            }
        }
        intersect_lines(planes[0], planes[1])
    }

    fn centered_origin(
        self,
        rows: [[f64; 3]; 3],
        axis: usize,
        contact: f64,
        size: Point,
        main: [f64; 3],
    ) -> Option<Point> {
        let seed = self.seed.map(f64::from);
        centered_origins_on_line(self.transform, rows, axis, contact, size, main, seed)
            .into_iter()
            .flatten()
            .min_by(|&left, &right| {
                distance_squared(left, seed).total_cmp(&distance_squared(right, seed))
            })
    }

    fn project(self, attachment: Attachment, size: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let origin = finite_origin(self.attached_origin(attachment, size)?)?;
        project_at(self.transform, origin, size)
    }

    fn collision_lock(self, attachment: Attachment, size: [f32; 2], axis: usize) -> CollisionLock {
        let rows = homography_rows(self.transform);
        if let Some(contact) = attachment.contacts[axis] {
            let size = size.map(f64::from);
            if contact.align == PlacementAlign::Center && varies_in_depth(rows[2], size) {
                return CollisionLock {
                    axis,
                    coordinate: contact.coordinate,
                    align: Some(PlacementAlign::Center),
                    kind: CollisionLockKind::PerspectiveCenter,
                };
            }
            return CollisionLock {
                axis,
                coordinate: contact.coordinate,
                align: Some(contact.align),
                kind: CollisionLockKind::Line(contact.plane(rows, axis, size)),
            };
        }
        let coordinate = self.sampled_coordinate(attachment, axis);
        CollisionLock {
            axis,
            coordinate,
            align: None,
            kind: CollisionLockKind::Line(coordinate_plane(rows, axis, coordinate)),
        }
    }

    fn place(
        self,
        attachment: Attachment,
        shifted: [f32; 2],
        size: [f32; 2],
        viewport: Rect,
        limits: ShiftLimits,
    ) -> Option<(Rect, ProjectedBox)> {
        if limits.axes == [false; 2] {
            return self.project(attachment, size);
        }
        let origin = self.attached_origin(attachment, size);
        let lock = locked_axis(limits.axes).map(|axis| self.collision_lock(attachment, size, axis));
        let unshifted = origin.and_then(finite_origin);
        let shifted_origin = (shifted != attachment.origin)
            .then(|| self.attached_origin(attachment.moved_to(shifted), size))
            .flatten();
        let desired = shifted_origin
            .and_then(finite_origin)
            .or(unshifted)
            .unwrap_or(self.seed);
        ProjectiveFit::new(self.transform, size, Some(viewport), limits, lock)
            .clamp(desired)
            .or_else(|| {
                let fit = ProjectiveFit::new(self.transform, size, None, limits, lock);
                let view = rect_axes(viewport);
                [Some(desired), unshifted, Some(self.seed)]
                    .into_iter()
                    .flatten()
                    .filter_map(|origin| fit.clamp(origin))
                    .min_by(|(left, left_quad), (right, right_quad)| {
                        left_quad
                            .overflow(view, [true; 2])
                            .total_cmp(&right_quad.overflow(view, [true; 2]))
                            .then_with(|| nearest_rect(left, right, desired.map(f64::from)))
                    })
            })
    }
}

impl AxisContact {
    fn plane(self, rows: [[f64; 3]; 3], axis: usize, size: Point) -> [f64; 3] {
        let row = coordinate_plane(rows, axis, self.coordinate);
        if self.align == PlacementAlign::Center {
            return [row[0], row[1], evaluate(row, size.map(|span| span * 0.5))];
        }
        let sign = if self.align == PlacementAlign::Start {
            1.0
        } else {
            -1.0
        };
        CornerPlane {
            row: row.map(|coefficient| sign * coefficient),
            support: CornerSupport::Inside,
        }
        .continuous(size)
    }
}

fn varies_in_depth(depth: [f64; 3], size: Point) -> bool {
    depth[0] * size[0] != 0.0 || depth[1] * size[1] != 0.0
}

fn quadratic_roots(a: f64, b: f64, c: f64) -> [Option<f64>; 2] {
    if a == 0.0 {
        return [
            if b == 0.0 {
                (c == 0.0).then_some(0.0)
            } else {
                Some(-c / b)
            },
            None,
        ];
    }
    let scale = a.abs().max(b.abs()).max(c.abs());
    let [a, b, c] = [a / scale, b / scale, c / scale];
    let discriminant = b.mul_add(b, -4.0 * a * c);
    if discriminant < 0.0 {
        return [None; 2];
    }
    let q = -0.5 * (b + discriminant.sqrt().copysign(b));
    if q == 0.0 {
        [Some(-0.5 * b / a), None]
    } else {
        [Some(q / a), Some(c / q)]
    }
}

#[derive(Clone, Copy)]
enum CollisionLockKind {
    Line([f64; 3]),
    PerspectiveCenter,
}

#[derive(Clone, Copy)]
struct CollisionLock {
    axis: usize,
    coordinate: f64,
    align: Option<PlacementAlign>,
    kind: CollisionLockKind,
}

fn centered_origins_on_line(
    transform: Homography2d,
    rows: [[f64; 3]; 3],
    axis: usize,
    contact: f64,
    size: Point,
    main: [f64; 3],
    seed: Point,
) -> [Option<Point>; 12] {
    let mut results = [None; 12];
    let Some(line) = ParametricLine::new(main) else {
        return results;
    };
    let base = line.point(seed[line.axis]);
    let numerator = coordinate_plane(rows, axis, contact);
    let depth = rows[2];
    let dn = line.rate(numerator);
    let dw = line.rate(depth);
    let corners = |point: Point| quad_corners(point, [point[0] + size[0], point[1] + size[1]]);
    let terms = corners(base).map(|point| [evaluate(numerator, point), evaluate(depth, point)]);
    let mut count = 0;
    for (index, &[n0, w0]) in terms.iter().enumerate() {
        for &[n1, w1] in &terms[index + 1..] {
            for delta in quadratic_roots(
                2.0 * dn * dw,
                dn * (w0 + w1) + dw * (n0 + n1),
                n0 * w1 + n1 * w0,
            )
            .into_iter()
            .flatten()
            {
                let point = line.point(base[line.axis] + delta);
                if ProjectedBox::project(transform, corners(point)).is_some_and(|quad| {
                    let [start, end] = range(quad.corners.iter().map(|point| point[axis]));
                    let error = (start.midpoint(end) - contact).abs();
                    error <= start.abs().max(end.abs()).max(1.0) * (64.0 * f64::EPSILON)
                }) && count < results.len()
                {
                    results[count] = Some(point);
                    count += 1;
                }
            }
        }
    }
    results
}

impl CollisionLock {
    fn matches(self, quad: ProjectedBox) -> bool {
        let axis = self.axis;
        let [start, end] = range(quad.corners.iter().map(|point| point[axis]));
        let coordinate = match self.align {
            Some(PlacementAlign::Start) => start,
            Some(PlacementAlign::End) => end,
            Some(PlacementAlign::Center) => start.midpoint(end),
            None => quad.corners[0][axis],
        };
        coordinate as f32 == self.coordinate as f32
            || (coordinate - self.coordinate).abs() <= PROJECTED_TOLERANCE
    }
}

fn locked_axis(axes: [bool; 2]) -> Option<usize> {
    match axes {
        [true, false] => Some(1),
        [false, true] => Some(0),
        _ => None,
    }
}

fn projected_arrow(
    transform: Homography2d,
    corners: [Point; 4],
    local: Rect,
    aim: [f32; 2],
    facing: PlacementSide,
    padding: f32,
) -> ArrowLayout {
    let [_, _, w] = homography_rows(transform);
    let aim = aim.map(f64::from);
    let (edge, [first, second], screen_fraction) = facing_edge(corners, aim, facing);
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

fn coordinate_plane(rows: [[f64; 3]; 3], axis: usize, coordinate: f64) -> [f64; 3] {
    std::array::from_fn(|column| rows[axis][column] - coordinate * rows[2][column])
}

fn finite_origin(point: Point) -> Option<[f32; 2]> {
    let origin = point.map(|value| value as f32);
    origin.into_iter().all(f32::is_finite).then_some(origin)
}

fn intersect_lines([ax, ay, offset_a]: [f64; 3], [bx, by, offset_b]: [f64; 3]) -> Option<Point> {
    let determinant = ax * by - ay * bx;
    (determinant != 0.0).then(|| {
        [
            (ay * offset_b - by * offset_a) / determinant,
            (bx * offset_a - ax * offset_b) / determinant,
        ]
    })
}

#[derive(Clone, Copy)]
struct ParametricLine {
    axis: usize,
    intercept: f64,
    slope: f64,
}

impl ParametricLine {
    fn new(line: [f64; 3]) -> Option<Self> {
        let fixed = usize::from(line[1].abs() > line[0].abs());
        let axis = 1 - fixed;
        (line[fixed] != 0.0 && line.into_iter().all(f64::is_finite)).then(|| Self {
            axis,
            intercept: -line[2] / line[fixed],
            slope: -line[axis] / line[fixed],
        })
    }

    fn point(self, coordinate: f64) -> Point {
        let mut point = [self.slope.mul_add(coordinate, self.intercept); 2];
        point[self.axis] = coordinate;
        point
    }

    fn rate(self, row: [f64; 3]) -> f64 {
        row[1 - self.axis].mul_add(self.slope, row[self.axis])
    }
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

    fn continuous(self, size: Point) -> [f64; 3] {
        let offset = std::array::from_fn(|axis| if self.endpoint(axis) { size[axis] } else { 0.0 });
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
    let rows = homography_rows(transform);
    let w = rows[2];
    let plane = |axis: usize, limit: f64, sign: f64, support| CornerPlane {
        row: coordinate_plane(rows, axis, limit).map(|coefficient| sign * coefficient),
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

#[derive(Clone, Copy)]
struct ProjectiveFit {
    transform: Homography2d,
    size: [f32; 2],
    viewport: Option<Rect>,
    limits: ShiftLimits,
    lock: Option<CollisionLock>,
    planes: [[f64; 3]; 9],
}

impl ProjectiveFit {
    fn new(
        transform: Homography2d,
        size: [f32; 2],
        viewport: Option<Rect>,
        limits: ShiftLimits,
        lock: Option<CollisionLock>,
    ) -> Self {
        Self {
            transform,
            size,
            viewport,
            limits,
            lock,
            planes: shift_planes(transform, viewport, limits)
                .map(|plane| plane.continuous(size.map(f64::from))),
        }
    }

    fn clamp(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        if !wanted.into_iter().all(f32::is_finite) {
            return None;
        }
        let placed = self.verify(wanted).or_else(|| self.search(wanted))?;
        if self.rounded_corners_fit(placed.0) {
            return Some(placed);
        }
        self.with_rounding_margin(placed.0)
            .and_then(|inset| inset.search(wanted))
            .filter(|(local, _)| self.rounded_corners_fit(*local))
            .or(Some(placed))
    }

    fn search(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        match self.lock {
            Some(lock) => match lock.kind {
                CollisionLockKind::Line(line) => self
                    .on_line(line, wanted)
                    .or_else(|| self.on_lattice(wanted)),
                CollisionLockKind::PerspectiveCenter => {
                    self.on_perspective_center(lock, wanted).or_else(|| {
                        let rows = homography_rows(self.transform);
                        let linear = AxisContact {
                            align: PlacementAlign::Center,
                            coordinate: lock.coordinate,
                        }
                        .plane(rows, lock.axis, self.size.map(f64::from));
                        self.on_line(linear, wanted)
                            .or_else(|| self.on_lattice_with_line(wanted, Some(linear)))
                    })
                }
            },
            None => self.on_plane(wanted).or_else(|| self.on_lattice(wanted)),
        }
    }

    /// Solve perspective midpoint constraints along bounding half-planes and local slices.
    fn on_perspective_center(
        &self,
        lock: CollisionLock,
        wanted: [f32; 2],
    ) -> Option<(Rect, ProjectedBox)> {
        let rows = homography_rows(self.transform);
        let size = self.size.map(f64::from);
        let desired = wanted.map(f64::from);
        let mut best: Option<(Rect, ProjectedBox)> = None;
        let mut consider = |origin: [f32; 2]| {
            if let Some(candidate) = self.verify(origin) {
                best = match best {
                    Some(current) if nearest_rect(&current.0, &candidate.0, desired).is_le() => {
                        Some(current)
                    }
                    _ => Some(candidate),
                };
            }
        };
        let mut probe_neighbors = |point: Point| {
            let Some(base) = finite_origin(point) else {
                return;
            };
            consider(base);
            for dx in [base[0].next_down(), base[0], base[0].next_up()] {
                for dy in [base[1].next_down(), base[1], base[1].next_up()] {
                    consider([dx, dy]);
                }
            }
            for fixed_axis in 0..2 {
                let value = base[fixed_axis];
                for slice in [value.next_down(), value, value.next_up()] {
                    let mut line = [0.0, 0.0, -f64::from(slice)];
                    line[fixed_axis] = 1.0;
                    for root in centered_origins_on_line(
                        self.transform,
                        rows,
                        lock.axis,
                        lock.coordinate,
                        size,
                        line,
                        point,
                    )
                    .into_iter()
                    .flatten()
                    {
                        let Some(snapped) = finite_origin(root) else {
                            continue;
                        };
                        let free = 1 - fixed_axis;
                        for other in [
                            snapped[free].next_down(),
                            snapped[free],
                            snapped[free].next_up(),
                        ] {
                            let mut candidate = [0.0; 2];
                            candidate[fixed_axis] = slice;
                            candidate[free] = other;
                            consider(candidate);
                        }
                    }
                }
            }
        };
        let mut feasible_points = [[0.0; 2]; 16];
        let mut feasible_len = 0;
        let is_feasible = |point: Point| {
            point.into_iter().all(|v| v.abs() <= f64::from(f32::MAX))
                && self.planes.iter().all(|&plane @ [x, y, offset]| {
                    let error =
                        (x.abs() * point[0].abs() + y.abs() * point[1].abs() + offset.abs())
                            * (8.0 * f64::EPSILON);
                    evaluate(plane, point) >= -error
                })
        };
        for plane in self.planes {
            for point in centered_origins_on_line(
                self.transform,
                rows,
                lock.axis,
                lock.coordinate,
                size,
                plane,
                desired,
            )
            .into_iter()
            .flatten()
            {
                probe_neighbors(point);
                if is_feasible(point) && feasible_len < feasible_points.len() {
                    feasible_points[feasible_len] = point;
                    feasible_len += 1;
                }
            }
        }
        probe_neighbors(desired);
        for i in 0..feasible_len {
            for j in i + 1..feasible_len {
                let midpoint = [
                    feasible_points[i][0].midpoint(feasible_points[j][0]),
                    feasible_points[i][1].midpoint(feasible_points[j][1]),
                ];
                probe_neighbors(midpoint);
            }
        }
        best
    }

    fn rounded_corners_fit(&self, local: Rect) -> bool {
        let ranges = rect_ranges(local);
        let rounded = ranges.map(|[start, end]| [start, f64::from(end as f32)]);
        if ranges
            .into_iter()
            .zip(rounded)
            .all(|(exact, rounded)| exact[1] >= rounded[1])
        {
            return true;
        }
        let [[left, right], [top, bottom]] = rounded;
        ProjectedBox::project(self.transform, quad_corners([left, top], [right, bottom]))
            .is_some_and(|quad| {
                self.viewport
                    .is_none_or(|viewport| quad.fits(viewport, 0.0))
                    && self.lock.is_none_or(|lock| lock.matches(quad))
            })
    }

    /// Prefer a placement that is also safe for point queries with rounded far corners.
    fn with_rounding_margin(self, local: Rect) -> Option<Self> {
        let margin = rect_ranges(local).map(|[_, end]| {
            let end = end as f32;
            (f64::from(end.next_up()) - f64::from(end.next_down())) * 0.5
        });
        if !margin.into_iter().all(f64::is_finite) {
            return None;
        }
        let size = self.size.map(f64::from);
        let enlarged = std::array::from_fn(|axis| size[axis] + margin[axis]);
        let planes = shift_planes(self.transform, self.viewport, self.limits).map(|plane| {
            plane.continuous(if plane.support == CornerSupport::Tether {
                size
            } else {
                enlarged
            })
        });
        Some(Self { planes, ..self })
    }

    fn verify(&self, origin: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let (local, quad) = project_at(self.transform, origin, self.size)?;
        (self
            .viewport
            .is_none_or(|viewport| quad.fits(viewport, 0.0))
            && self.lock.is_none_or(|lock| lock.matches(quad))
            && quad.respects_tether(self.limits))
        .then_some((local, quad))
    }

    fn on_plane(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let desired = wanted.map(f64::from);
        let finite = |point: &Point| point.iter().all(|value| value.abs() <= f64::from(f32::MAX));
        let feasible = |point: &Point| {
            finite(point)
                && self.planes.iter().all(|&plane @ [x, y, offset]| {
                    let error =
                        (x.abs() * point[0].abs() + y.abs() * point[1].abs() + offset.abs())
                            * (8.0 * f64::EPSILON);
                    evaluate(plane, *point) >= -error
                })
        };
        let center = std::iter::once(desired)
            .chain(support_points(&self.planes, desired))
            .filter(feasible)
            .min_by(|&left, &right| {
                distance_squared(left, desired).total_cmp(&distance_squared(right, desired))
            })
            .and_then(finite_origin)?;
        self.verify(center)
            .or_else(|| self.scan_lines(center, wanted, 64))
            .or_else(|| {
                support_points(&self.planes, desired)
                    .filter(feasible)
                    .filter_map(|point| self.scan_lines(point.map(|value| value as f32), wanted, 4))
                    .min_by(|(left, _), (right, _)| nearest_rect(left, right, desired))
            })
            .or_else(|| self.scan_slice_interval(wanted))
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
                .flat_map(|(axis, pair)| pair.map(|fixed| (axis, fixed)))
                .filter_map(|(axis, fixed)| self.on_slice(axis, fixed, wanted))
                .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted.map(f64::from)));
            if fit.is_some() {
                return fit;
            }
            neighbors = neighbors.map(|[low, high]| [low.next_down(), high.next_up()]);
        }
        None
    }

    fn on_slice(
        &self,
        fixed_axis: usize,
        fixed: f32,
        wanted: [f32; 2],
    ) -> Option<(Rect, ProjectedBox)> {
        let mut line = [0.0, 0.0, -f64::from(fixed)];
        line[fixed_axis] = 1.0;
        self.on_line(line, wanted)
    }

    /// Intersect the placement half-planes along a collision-space lock or a local slice.
    fn on_line(&self, line: [f64; 3], wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let line = ParametricLine::new(line)?;
        let ParametricLine {
            axis,
            intercept,
            slope,
        } = line;
        let fixed = 1 - axis;
        let mut interval = ORIGIN_RANGE;
        for plane in self.planes {
            clip_interval(
                &mut interval,
                line.rate(plane),
                plane[fixed].mul_add(intercept, plane[2]),
            )?;
        }
        let [low, high] = interval;
        let wanted = wanted.map(f64::from);
        let aim = (wanted[axis] + slope * (wanted[fixed] - intercept)) / (1.0 + slope * slope);
        let nearest = aim.clamp(low, high) as f32;
        [nearest, nearest.next_down(), nearest.next_up()]
            .into_iter()
            .filter_map(|coordinate| self.verify(finite_origin(line.point(f64::from(coordinate)))?))
            .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted))
    }

    /// Exhaust the shorter representable interval when it fits the slice budget.
    fn scan_slice_interval(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        const MAX_SLICES: u32 = 4096;
        let (axis, mut fixed, steps) = (0..2)
            .filter_map(|axis| {
                let [low, high] = slice_interval(&self.planes, axis)?;
                let start = float_up(low, false);
                let end = float_down(high, false);
                let steps = float_rank(end).checked_sub(float_rank(start))?;
                (steps < MAX_SLICES).then_some((axis, start, steps))
            })
            .min_by_key(|(_, _, steps)| *steps)?;
        (0..=steps)
            .filter_map(|_| {
                let at = fixed;
                fixed = fixed.next_up();
                self.on_slice(axis, at, wanted)
            })
            .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted.map(f64::from)))
    }

    /// Search the integer lattice in each intersecting pair of f32 exponent bins.
    fn on_lattice(&self, wanted: [f32; 2]) -> Option<(Rect, ProjectedBox)> {
        let line = match self.lock {
            Some(lock) => match lock.kind {
                CollisionLockKind::Line(line) => Some(line),
                CollisionLockKind::PerspectiveCenter => return None,
            },
            None => None,
        };
        self.on_lattice_with_line(wanted, line)
    }

    fn on_lattice_with_line(
        &self,
        wanted: [f32; 2],
        line: Option<[f64; 3]>,
    ) -> Option<(Rect, ProjectedBox)> {
        let mut planes = [[0.0; 3]; 13];
        planes[..self.planes.len()].copy_from_slice(&self.planes);
        if let Some(line) = line {
            planes[9] = line;
            planes[10] = line.map(|value| -value);
        }
        let x_range = slice_interval(&planes, 0)?;
        for x in float_bins(x_range) {
            // Clip the paired exponent bins to those that can meet this x bin.
            let [low, high] = x.bounds;
            planes[11] = [1.0, 0.0, -low];
            planes[12] = [-1.0, 0.0, high];
            if let Some(y_range) = slice_interval(&planes, 1) {
                let wanted = wanted.map(f64::from);
                if let Some(placed) = float_bins(y_range)
                    .find_map(|y| self.lattice_in_bin(&planes[..11], [x, y], wanted))
                {
                    return Some(placed);
                }
            }
        }
        None
    }

    fn lattice_in_bin(
        &self,
        planes: &[[f64; 3]],
        bins: [FloatBin; 2],
        wanted: Point,
    ) -> Option<(Rect, ProjectedBox)> {
        let [x, y] = bins;
        let [low, high] = y.indices();
        let mut lattice = [[0; 3]; 13];
        for (index, (entry, &[a, b, c])) in lattice.iter_mut().zip(planes).enumerate() {
            // Only the front-plane inequality (index 0) is strict.
            *entry = integer_plane([a * x.step, b * y.step, c], index == 0)?;
        }
        lattice[11] = [0, 1, -low];
        lattice[12] = [0, -1, high];
        let mut interval = x.indices();
        for &[a, b, c] in &lattice {
            if b == 0 {
                clip_lattice(&mut interval, a, c)?;
            }
        }
        let aim = std::array::from_fn(|axis| (wanted[axis] / bins[axis].step).round() as i128);
        lattice
            .iter()
            .filter(|plane| plane[1] > 0)
            .filter_map(|&lower| {
                let interval = active_lattice_bound(&lattice, lower, interval)?;
                lattice
                    .iter()
                    .filter(|plane| plane[1] < 0)
                    .filter_map(|&upper| {
                        let interval = active_lattice_bound(&lattice, upper, interval)?;
                        let point = lattice_point(lower, upper, interval, aim)?;
                        self.verify(std::array::from_fn(|axis| {
                            (point[axis] as f64 * bins[axis].step) as f32
                        }))
                    })
                    .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted))
            })
            .min_by(|(left, _), (right, _)| nearest_rect(left, right, wanted))
    }
}

const ORIGIN_RANGE: Point = [-(f32::MAX as f64), f32::MAX as f64];

#[derive(Clone, Copy)]
struct FloatBin {
    bounds: Point,
    step: f64,
}

impl FloatBin {
    fn indices(self) -> [i128; 2] {
        self.bounds.map(|value| (value / self.step) as i128)
    }
}

fn float_bins([low, high]: Point) -> impl Iterator<Item = FloatBin> {
    // Round outwards to include endpoints affected by continuous clipping arithmetic.
    let mut next = float_down(low, false);
    let end = float_up(high, false);
    std::iter::from_fn(move || {
        if next > end || !next.is_finite() {
            return None;
        }
        let exponent = next.to_bits() & 0x7f80_0000;
        let base = f32::from_bits(exponent);
        let last = if next < 0.0 {
            -base
        } else {
            f32::from_bits(exponent | 0x007f_ffff)
        }
        .min(end);
        let bin = FloatBin {
            bounds: [next, last].map(f64::from),
            step: f64::from(base.next_up()) - f64::from(base),
        };
        next = last.next_up();
        Some(bin)
    })
}

type LatticePlane = [i128; 3];

/// Normalize the two lattice-variable coefficients to coprime integers, then round the constant
/// according to strictness so tiny constants never overflow the variable coefficients.
fn integer_plane(row: [f64; 3], strict: bool) -> Option<LatticePlane> {
    let decompose = |value: f64| -> (i128, i32) {
        let bits = value.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let mantissa = (bits & ((1 << 52) - 1)) | (u64::from(exponent != 0) << 52);
        if mantissa == 0 {
            return (0, 0);
        }
        let zeros = mantissa.trailing_zeros();
        let significand = i128::from(mantissa >> zeros);
        let significand = if value < 0.0 {
            -significand
        } else {
            significand
        };
        (significand, exponent.max(1) - 1075 + zeros as i32)
    };
    let [pa, pb, pc] = row.map(decompose);
    let Some(common) = [pa, pb]
        .into_iter()
        .filter(|part| part.0 != 0)
        .map(|part| part.1)
        .min()
    else {
        let satisfied = if strict { row[2] > 0.0 } else { row[2] >= 0.0 };
        return Some([0, 0, if satisfied { 0 } else { -1 }]);
    };
    let scale_var = |(significand, exponent): (i128, i32)| -> Option<i128> {
        if significand == 0 {
            Some(0)
        } else {
            let shift = u32::try_from(exponent - common).ok()?;
            significand.checked_mul(2_i128.checked_pow(shift)?)
        }
    };
    let (a, b) = (scale_var(pa)?, scale_var(pb)?);
    let gcd = integer_gcd(a, b);
    let (a, b) = (a / gcd, b / gcd);
    let c = if pc.0 == 0 {
        if strict { -1 } else { 0 }
    } else {
        let shift = pc.1 - common;
        if shift >= 0 {
            if let Some(num) = u32::try_from(shift)
                .ok()
                .and_then(|s| 2_i128.checked_pow(s))
                .and_then(|pow| pc.0.checked_mul(pow))
            {
                let adjusted = if strict { num.checked_sub(1)? } else { num };
                adjusted.div_euclid(gcd)
            } else {
                // Constant dominates any f32 bin index (|k|, |m| <= 2^24).
                let scaled = row[2] * 2.0_f64.powi(-common) / (gcd as f64);
                let bound = (a.abs() as f64 + b.abs() as f64) * 33_554_432.0;
                if scaled.abs() > bound {
                    return Some([0, 0, if scaled > 0.0 { 0 } else { -1 }]);
                }
                return None;
            }
        } else {
            let neg_shift = u32::try_from(-shift).ok()?;
            if let Some(denom) = 2_i128
                .checked_pow(neg_shift)
                .and_then(|pow| gcd.checked_mul(pow))
            {
                let adjusted = if strict { pc.0.checked_sub(1)? } else { pc.0 };
                adjusted.div_euclid(denom)
            } else {
                // |pc.0| < 2^53 < denom, so 0 < |pc.0 / denom| < 1.
                if pc.0 > 0 { 0 } else { -1 }
            }
        }
    };
    Some([a, b, c])
}

fn integer_gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn clip_lattice(interval: &mut [i128; 2], normal: i128, offset: i128) -> Option<()> {
    if normal > 0 {
        interval[0] = interval[0].max(offset.div_euclid(normal).checked_neg()?);
    } else if normal < 0 {
        interval[1] = interval[1].min(offset.div_euclid(normal.checked_neg()?));
    } else if offset < 0 {
        return None;
    }
    (interval[0] <= interval[1]).then_some(())
}

/// Find the x interval on which this lower or upper line bounds the polygon.
fn active_lattice_bound(
    planes: &[LatticePlane],
    bound: LatticePlane,
    mut interval: [i128; 2],
) -> Option<[i128; 2]> {
    let denominator = bound[1].checked_abs()?;
    for &plane in planes {
        if plane != bound && plane[1].signum() == bound[1].signum() {
            let other = plane[1].checked_abs()?;
            let eliminate = |axis: usize| {
                plane[axis]
                    .checked_mul(denominator)?
                    .checked_sub(bound[axis].checked_mul(other)?)
            };
            clip_lattice(&mut interval, eliminate(0)?, eliminate(2)?)?;
        }
    }
    Some(interval)
}

#[derive(Clone, Copy)]
struct FloorLine {
    slope: i128,
    offset: i128,
    divisor: i128,
}

impl FloorLine {
    fn at(self, x: i128) -> Option<i128> {
        Some(
            self.slope
                .checked_mul(x)?
                .checked_add(self.offset)?
                .div_euclid(self.divisor),
        )
    }
}

fn lattice_point(
    lower: LatticePlane,
    upper: LatticePlane,
    [low, high]: [i128; 2],
    wanted: [i128; 2],
) -> Option<[i128; 2]> {
    let ceiling = FloorLine {
        slope: lower[0],
        offset: lower[2],
        divisor: lower[1],
    };
    let floor = FloorLine {
        slope: upper[0],
        offset: upper[2],
        divisor: upper[1].checked_neg()?,
    };
    let candidate = |x| {
        let min_y = ceiling.at(x)?.checked_neg()?;
        let max_y = floor.at(x)?;
        (min_y <= max_y).then(|| [x, wanted[1].clamp(min_y, max_y)])
    };
    candidate(wanted[0].clamp(low, high)).or_else(|| {
        // At a fixed x, the highest integer y maximizes the lower half-plane slack.
        let from_low = FloorLine {
            offset: floor.slope.checked_mul(low)?.checked_add(floor.offset)?,
            ..floor
        };
        let x = maximize_floor_linear(from_low, [lower[0], lower[1]], high - low)? + low;
        candidate(x)
    })
}

/// Maximize `p*x + q*line.at(x)` on integer `0..=end` by Euclidean reduction.
fn maximize_floor_linear(line: FloorLine, [p, q]: [i128; 2], end: i128) -> Option<i128> {
    let d = line.divisor;
    let a = line.slope.rem_euclid(d);
    let b = line.offset.rem_euclid(d);
    let p = p.checked_add(q.checked_mul(line.slope.div_euclid(d))?)?;
    let reduced = FloorLine {
        slope: a,
        offset: b,
        divisor: d,
    };
    let last = reduced.at(end)?;
    if last == 0 || q == 0 {
        return Some(if p >= 0 { end } else { 0 });
    }
    if p >= 0 && q >= 0 {
        return Some(end);
    }
    if p <= 0 && q <= 0 {
        return Some(0);
    }
    // When the terms oppose one another, only the first or last x of each
    // staircase step can win. Inverting those steps replaces d by a < d.
    let (endpoint, offset) = if p > 0 {
        (end, d - 1 - b)
    } else {
        (0, (d - b).checked_add(a - 1)?)
    };
    let inverse = FloorLine {
        slope: d,
        offset,
        divisor: a,
    };
    let x = inverse.at(maximize_floor_linear(inverse, [q, p], last - 1)?)?;
    let delta = p
        .checked_mul(x - endpoint)?
        .checked_add(q.checked_mul(reduced.at(x)? - reduced.at(endpoint)?)?)?;
    Some(if delta > 0 { x } else { endpoint })
}

fn clip_interval(interval: &mut Point, normal: f64, offset: f64) -> Option<()> {
    if normal > 0.0 {
        interval[0] = interval[0].max(-offset / normal);
    } else if normal < 0.0 {
        interval[1] = interval[1].min(-offset / normal);
    } else if offset < 0.0 {
        return None;
    }
    (interval[0] <= interval[1]).then_some(())
}

/// Eliminate the paired coordinate to bound all possible slices on this axis.
fn slice_interval(planes: &[[f64; 3]], axis: usize) -> Option<Point> {
    let other = 1 - axis;
    let mut interval = ORIGIN_RANGE;
    for lower in planes {
        if lower[other] == 0.0 {
            clip_interval(&mut interval, lower[axis], lower[2])?;
        } else if lower[other] > 0.0 {
            for upper in planes.iter().filter(|upper| upper[other] < 0.0) {
                clip_interval(
                    &mut interval,
                    lower[other] * upper[axis] - upper[other] * lower[axis],
                    lower[other] * upper[2] - upper[other] * lower[2],
                )?;
            }
        }
    }
    Some(interval)
}

fn float_rank(value: f32) -> u32 {
    let bits = value.to_bits();
    let zero = 1 << 31;
    if value.is_sign_negative() {
        zero - (bits & !zero)
    } else {
        zero + bits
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
    let vertices = planes.iter().enumerate().flat_map(|(index, &plane)| {
        planes[index + 1..]
            .iter()
            .filter_map(move |&other| intersect_lines(plane, other))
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
