#![forbid(unsafe_code)]

use std::hint::black_box;

use allocation_counter::measure;
use fret_core::{
    Direction, NodeId, NodeKind, NodeStyle, UiTree,
    behaviors::{
        AnchorPlacement, AnchorPlacementSpec, FallbackStrategy, FitStatus, FloatingEngine,
        FloatingSpec, GeometryInput, Layer, LayerKind, OpenPresentation, PlacedLayer, Placement,
        PlacementAdjustments, PlacementAlign, PlacementConfigError, PlacementPipeline,
        PlacementSide, PlacementSize, PlacementStatus, PlacementStep, PlacementTarget,
        PlacementVisibility, compute_placement,
    },
    layout::{ArrowLayout, LayoutDirection, LayoutPass, Length, ViewportMetrics},
};
use fret_render::{Affine2d, Homography2d, Rect};

use AnchorPlacement as A;
use PlacementAdjustments as Adjust;
use PlacementSide::{Above, Below, Left, Right};
use PlacementStep::{Arrow, Flip, Hide, Offset, Shift, Size};

const VIEWPORT: Rect = Rect::new(0.0, 0.0, 200.0, 160.0);
const SQUARE_VIEW: Rect = Rect::new(0.0, 0.0, 128.0, 128.0);
const COUNTEREXAMPLE: Homography2d =
    Homography2d([[0.0, 1.0, -0.005], [-1.0, 0.0, 0.0], [100.0, 0.0, 1.0]]);
const X_PERSPECTIVE: Homography2d =
    Homography2d([[1.0, 0.0, -1.0 / 64.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
const Y_PERSPECTIVE: Homography2d =
    Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, -1.0 / 64.0], [0.0, 0.0, 1.0]]);
const RECEDING_Y: Homography2d =
    Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, 1.0 / 16.0], [0.0, 0.0, 1.0]]);
const THIN_FIT: Homography2d =
    Homography2d([[7168.0, 0.0, 0.0], [13312.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
const LARGE_SHEAR: Homography2d = Homography2d([
    [257.0, 0.0, 0.0],
    [263.0, 16.0, 0.0],
    [0.0, -6_316_012.0, 1.0],
]);

fn pipeline(steps: &[PlacementStep]) -> PlacementPipeline {
    PlacementPipeline::try_from_steps(steps).unwrap()
}

fn virtual_input(reference: Rect, viewport: Rect, size: [f32; 2]) -> GeometryInput {
    GeometryInput::new(
        NodeId::default(),
        PlacementTarget::Rect(reference),
        viewport,
        size,
    )
}

fn point_input(point: [f32; 2], viewport: Rect, size: [f32; 2]) -> GeometryInput {
    GeometryInput::new(
        NodeId::default(),
        PlacementTarget::Point(point),
        viewport,
        size,
    )
}

fn place(input: GeometryInput, pipeline: &PlacementPipeline) -> PlacedLayer {
    FloatingEngine::finish(
        &FloatingEngine::resolve(input, pipeline),
        input.natural_local,
    )
    .placed()
    .unwrap()
}

fn place_floating(spec: FloatingSpec, direction: LayoutDirection) -> PlacedLayer {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(10.0);
            style.height = Length::Px(10.0);
            style.direction = direction;
        }),
    );
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Popover));
    request.floating = Some(spec);
    tree.open_presentation(request).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
    tree.layer_placement(popup).unwrap()
}

fn close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 0.002, "{actual} != {expected}");
}

fn corners(rect: Rect) -> [[f32; 2]; 4] {
    let (x, y, right, bottom) = (rect.x, rect.y, rect.x + rect.width, rect.y + rect.height);
    [[x, y], [right, y], [right, bottom], [x, bottom]]
}

fn inside(rect: Rect, viewport: Rect) -> bool {
    corners(rect)
        .into_iter()
        .all(|[x, y]| viewport.contains(x, y))
}

fn assert_projected_inside(transform: Homography2d, rect: Rect, viewport: Rect) {
    for corner in corners(rect) {
        let [x, y] = transform.point(corner).unwrap();
        assert!(
            viewport.contains(x, y),
            "{rect:?}: {corner:?} maps to {x}, {y}"
        );
    }
}

fn shift(along_edge: bool, normal_to_edge: bool) -> PlacementStep {
    Shift {
        padding: 0.0,
        along_edge,
        normal_to_edge,
        limit_to_anchor: false,
    }
}

#[test]
fn pipeline_validation_is_order_independent_and_compact() {
    use PlacementConfigError::*;
    fn copy_value<Value: Copy>(value: Value) -> Value {
        value
    }
    let steps = [
        Offset {
            main: -2.0,
            cross: 1.0,
        },
        Flip {
            cross_axis: true,
            fallback: FallbackStrategy::Explicit(
                [A::TopEnd, A::StartStart, A::TopEnd, A::TopEnd],
                2,
            ),
        },
        Size(PlacementSize::FIT_AVAILABLE_MAIN),
        Shift {
            padding: 3.0,
            along_edge: true,
            normal_to_edge: false,
            limit_to_anchor: true,
        },
        Arrow { padding: 4.0 },
        Hide,
    ];
    let compiled = pipeline(&steps);
    let mut reordered = steps;
    reordered.reverse();
    assert_eq!(copy_value(compiled), pipeline(&reordered));
    assert!(std::mem::size_of::<PlacementPipeline>() <= 40);
    assert!(compiled.try_with_margin(4.0).is_ok());
    assert_eq!(compiled.try_with_margin(-1.0), Err(NegativeMargin));
    assert_eq!(compiled.try_with_margin(f32::NAN), Err(NonFinite));
    for step in steps {
        assert_eq!(
            PlacementPipeline::try_from_steps(&[step, step]),
            Err(DuplicateStep)
        );
    }
    for (step, error) in [
        (
            Offset {
                main: f32::NAN,
                cross: 0.0,
            },
            NonFinite,
        ),
        (
            Offset {
                main: 0.0,
                cross: f32::NEG_INFINITY,
            },
            NonFinite,
        ),
        (
            Arrow {
                padding: f32::INFINITY,
            },
            NonFinite,
        ),
        (Arrow { padding: -1.0 }, NegativePadding),
        (
            Shift {
                padding: -1.0,
                along_edge: true,
                normal_to_edge: true,
                limit_to_anchor: false,
            },
            NegativePadding,
        ),
        (
            Shift {
                padding: f32::NAN,
                along_edge: true,
                normal_to_edge: false,
                limit_to_anchor: false,
            },
            NonFinite,
        ),
        (
            Flip {
                cross_axis: false,
                fallback: FallbackStrategy::Explicit([A::Top; 4], 0),
            },
            InvalidFallbackLength,
        ),
        (
            Flip {
                cross_axis: false,
                fallback: FallbackStrategy::Explicit([A::Top; 4], 5),
            },
            InvalidFallbackLength,
        ),
        (
            Flip {
                cross_axis: false,
                fallback: FallbackStrategy::Explicit([A::Top; 4], 2),
            },
            DuplicateFallback,
        ),
    ] {
        assert_eq!(
            PlacementPipeline::try_from_steps(&[step]),
            Err(error),
            "{step:?}"
        );
    }
}

#[test]
fn pipeline_margin_and_signed_reference_offset_survive_both_adapters() {
    let anchor_spec = AnchorPlacementSpec {
        target: NodeId::default(),
        placement: A::BottomStart,
        offset: [-3.0, 4.0],
        flip: false,
        clamp_to_viewport: true,
    };
    let stages = PlacementPipeline::from_anchor_spec(anchor_spec)
        .try_with_margin(5.0)
        .unwrap();
    let input = virtual_input(Rect::new(40.0, 20.0, 10.0, 10.0), VIEWPORT, [10.0; 2]);
    let placed = place(input, &stages);
    assert_eq!(placed.bounds, Rect::new(37.0, 34.0, 10.0, 10.0));
    assert_eq!(placed.available_size, [190.0, 121.0]);
    let normalized = PlacementPipeline::from_anchor_spec(AnchorPlacementSpec {
        offset: [f32::NAN, f32::INFINITY],
        ..anchor_spec
    });
    assert_eq!(
        place(input, &normalized).bounds,
        Rect::new(40.0, 30.0, 10.0, 10.0)
    );

    let mut spec = FloatingSpec::new(input.target, A::TopStart);
    spec.pipeline = stages.try_with_reference_offset([3.0, -2.0]).unwrap();
    let placed = place_floating(spec, LayoutDirection::Ltr);
    assert_eq!(placed.side, Above);
    assert_eq!(placed.bounds, Rect::new(43.0, 8.0, 10.0, 10.0));
    assert_eq!(placed.available_size, [190.0, 13.0]);
    for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            stages.try_with_margin(non_finite),
            Err(PlacementConfigError::NonFinite)
        );
        for offset in [[non_finite, 0.0], [0.0, non_finite]] {
            assert_eq!(
                stages.try_with_reference_offset(offset),
                Err(PlacementConfigError::NonFinite)
            );
        }
    }
    assert_eq!(
        stages.try_with_margin(-1.0),
        Err(PlacementConfigError::NegativeMargin)
    );
}

#[test]
fn typed_rtl_attachment_and_reference_offset_survive_a_legacy_pipeline() {
    let reference = Rect::new(40.0, 20.0, 10.0, 10.0);
    let stages = PlacementPipeline::from_legacy_placement(
        Placement {
            side: Right,
            adjustments: Adjust::empty(),
            ..Placement::default()
        },
        PlacementSize::empty(),
        false,
    )
    .try_with_reference_offset([3.0, 0.0])
    .unwrap();
    let mut spec = FloatingSpec::new(PlacementTarget::Rect(reference), A::EndStart);
    spec.pipeline = stages;
    let placed = place_floating(spec, LayoutDirection::Rtl);
    assert_eq!(placed.side, Left);
    assert_eq!(placed.bounds.x, 27.0);

    let mut input = virtual_input(reference, VIEWPORT, [10.0; 2]);
    input.rtl = true;
    let physical = place(input, &stages);
    assert_eq!(physical.side, Right);
    assert_eq!(physical.bounds.x, 47.0);
}

#[test]
fn viewport_attachments_apply_offsets_before_limited_shift() {
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    let stages = pipeline(&[
        Offset {
            main: 7.0,
            cross: 3.0,
        },
        shift(true, false),
    ]);
    let legacy = PlacementPipeline::from_legacy_placement(
        Placement {
            adjustments: Adjust::empty(),
            ..Placement::default()
        },
        PlacementSize::empty(),
        false,
    );
    for (target, expected, legacy_y) in [
        (
            PlacementTarget::ViewportTop(90.0),
            Rect::new(43.0, 97.0, 20.0, 20.0),
            80.0,
        ),
        (
            PlacementTarget::ViewportCenter,
            Rect::new(43.0, 47.0, 20.0, 20.0),
            40.0,
        ),
    ] {
        let input = GeometryInput::new(NodeId::default(), target, viewport, [20.0; 2]);
        assert_eq!(place(input, &stages).bounds, expected);
        assert_eq!(
            place(input, &legacy).bounds,
            Rect::new(40.0, legacy_y, 20.0, 20.0)
        );
    }
    let input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::ViewportTop(90.0),
        viewport,
        [20.0; 2],
    );
    let stages = pipeline(&[
        Offset {
            main: 7.0,
            cross: 90.0,
        },
        shift(true, false),
    ]);
    assert_eq!(
        place(input, &stages).bounds,
        Rect::new(80.0, 97.0, 20.0, 20.0)
    );
}

#[test]
fn typed_viewport_targets_use_the_tree_surfaces_rtl_direction() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    let size = [20.0, 12.0];
    let stages = pipeline(&[Offset {
        main: 0.0,
        cross: 10.0,
    }]);
    for target in [
        PlacementTarget::ViewportCenter,
        PlacementTarget::ViewportTop(5.0),
    ] {
        let popup = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(size[0]);
                style.height = Length::Px(size[1]);
            }),
        );
        let mut spec = FloatingSpec::new(target, A::Bottom);
        spec.pipeline = stages;
        let mut request =
            OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
        request.floating = Some(spec);
        tree.open_presentation(request).unwrap();
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([100.0, 100.0])).with_direction(Direction::Rtl),
        );

        let mut input = GeometryInput::new(surface, target, viewport, size);
        input.rtl = true;
        assert_eq!(place(input, &stages).bounds.x, 30.0);
        assert_eq!(tree.layer_placement(popup).unwrap().bounds.x, 30.0);
    }
}

#[test]
fn viewport_center_fit_is_symmetric_about_the_offset_on_each_locked_axis() {
    let input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::ViewportCenter,
        Rect::new(0.0, 0.0, 100.0, 100.0),
        [80.0; 2],
    );
    for (shift_step, expected) in [
        (None, [20.0, 20.0]),
        (Some(shift(true, false)), [100.0, 20.0]),
        (Some(shift(false, true)), [20.0, 100.0]),
    ] {
        let steps = [
            Offset {
                main: 40.0,
                cross: -40.0,
            },
            Size(PlacementSize::FIT_AVAILABLE_MAIN | PlacementSize::FIT_AVAILABLE_CROSS),
            shift_step.unwrap_or(Hide),
        ];
        let plan = FloatingEngine::resolve(input, &pipeline(&steps));
        assert_eq!(plan.available_size(), expected);
        assert_eq!(plan.constraints().max, expected.map(Some));
    }
}

#[test]
fn viewport_center_fit_keeps_the_span_when_the_exact_center_is_between_floats() {
    let input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::ViewportCenter,
        Rect::new(16_777_216.0, 0.0, 2.0, 10.0),
        [2.0, 4.0],
    );
    let stages = pipeline(&[Size(PlacementSize::FIT_AVAILABLE_CROSS)]);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!(plan.available_size(), [2.0, 10.0]);
    assert_eq!(plan.constraints().max, [Some(2.0), None]);
    let placed = FloatingEngine::finish(&plan, [2.0, 4.0]).placed().unwrap();
    assert_eq!(placed.bounds.x, 16_777_216.0);
    assert!(!placed.overflowed_viewport());

    let wide = 2.0_f32.powi(56);
    let wide_input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::ViewportCenter,
        Rect::new(1.0, 0.0, wide, 10.0),
        [wide, 4.0],
    );
    let wide_plan = FloatingEngine::resolve(wide_input, &pipeline(&[]));
    let wide_placed = FloatingEngine::finish(&wide_plan, [wide, 4.0])
        .placed()
        .unwrap();
    assert_eq!(wide_placed.bounds.x, 1.0);
    assert!(!wide_placed.overflowed_viewport());

    let stages = pipeline(&[
        Offset {
            main: 0.0,
            cross: 0.25,
        },
        Size(PlacementSize::FIT_AVAILABLE_CROSS),
    ]);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!(plan.available_size(), [1.5, 10.0]);
    assert_eq!(plan.constraints().max, [Some(1.5), None]);
}

#[test]
fn explicit_flip_resolves_outward_offset_before_size_shift_and_arrow() {
    let stages = pipeline(&[
        Arrow { padding: 5.0 },
        shift(true, false),
        Size(PlacementSize::FIT_AVAILABLE_MAIN),
        Flip {
            cross_axis: true,
            fallback: FallbackStrategy::Explicit([A::TopEnd, A::TopStart, A::Start, A::End], 1),
        },
        Offset {
            main: 5.0,
            cross: 2.0,
        },
    ])
    .try_with_margin(4.0)
    .unwrap();
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    for (rtl, x, popup_x, offset) in [(false, 86.0, 76.0, 15.0), (true, 2.0, 4.0, 5.0)] {
        let mut input = virtual_input(Rect::new(x, 84.0, 12.0, 8.0), viewport, [20.0, 10.0]);
        input.rtl = rtl;
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!((plan.side(), plan.align()), (Above, PlacementAlign::End));
        assert_eq!(plan.available_size(), [92.0, 75.0]);
        assert_eq!(plan.constraints().max, [None, Some(75.0)]);
        let placed = FloatingEngine::finish(&plan, input.natural_local)
            .placed()
            .unwrap();
        assert_eq!(placed.bounds, Rect::new(popup_x, 69.0, 20.0, 10.0));
        assert_eq!(
            placed.arrow,
            Some(ArrowLayout {
                edge: Below,
                offset
            })
        );
        assert_eq!(placed.transform_origin(), [offset / 20.0, 1.0]);
        let remeasured = FloatingEngine::finish(&plan, [12.0, 1.0]).placed().unwrap();
        assert_eq!(remeasured.side, Above);
        assert_eq!(remeasured.bounds.y + remeasured.bounds.height, 79.0);
    }
}

#[test]
fn shift_keeps_the_unshifted_axis_and_can_tether_to_the_reference() {
    let view = Rect::new(0.0, 0.0, 100.0, 100.0);
    let input = virtual_input(Rect::new(105.0, 100.0, 0.0, 0.0), view, [20.0, 20.0]);
    let along = place(
        input,
        &pipeline(&[Shift {
            padding: 4.0,
            along_edge: true,
            normal_to_edge: false,
            limit_to_anchor: false,
        }]),
    );
    assert_eq!(along.bounds, Rect::new(76.0, 100.0, 20.0, 20.0));
    assert_eq!(along.available_size, [92.0, 0.0]);
    let normal = place(input, &pipeline(&[shift(false, true)]));
    assert_eq!(normal.bounds, Rect::new(105.0, 80.0, 20.0, 20.0));
    let tethered = place(
        input,
        &pipeline(&[Shift {
            padding: 4.0,
            along_edge: true,
            normal_to_edge: false,
            limit_to_anchor: true,
        }]),
    );
    assert_eq!(tethered.bounds, Rect::new(85.0, 100.0, 20.0, 20.0));
    let nudged = place(
        input,
        &pipeline(&[Offset {
            main: -3.0,
            cross: -2.0,
        }]),
    );
    assert_eq!(nudged.bounds, Rect::new(103.0, 97.0, 20.0, 20.0));
}

#[test]
fn visible_slice_picks_the_side_but_unclipped_layout_width_drives_reflow() {
    let mut input = virtual_input(
        Rect::new(20.0, 20.0, 90.0, 90.0),
        Rect::new(0.0, 0.0, 240.0, 140.0),
        [110.0, 70.0],
    );
    input.reference_clip = Some(Rect::new(20.0, 60.0, 28.0, 50.0));
    for (size_flag, natural_width, width) in [
        (PlacementSize::MATCH_ANCHOR_WIDTH, 110.0, Some(90.0)),
        (PlacementSize::MIN_ANCHOR_WIDTH, 65.0, Some(90.0)),
        (PlacementSize::MIN_ANCHOR_WIDTH, 110.0, None),
    ] {
        input.natural_local[0] = natural_width;
        let stages = pipeline(&[
            Offset {
                main: 5.0,
                cross: 0.0,
            },
            Flip {
                cross_axis: false,
                fallback: FallbackStrategy::OppositeOnly,
            },
            Size(size_flag | PlacementSize::FIT_AVAILABLE_MAIN),
            shift(true, false),
        ]);
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!(plan.side(), Above);
        assert_eq!(plan.fit_status(), FitStatus::Applied);
        assert_eq!(plan.available_size(), [240.0, 55.0]);
        assert_eq!(plan.constraints().width, width);
        assert_eq!(plan.constraints().max, [None, Some(55.0)]);
        let width = width.unwrap_or(natural_width);
        let placed = FloatingEngine::finish(&plan, [width, 55.0])
            .placed()
            .unwrap();
        assert_eq!(placed.anchor_point, [20.0, 60.0]);
        assert_eq!(placed.bounds, Rect::new(20.0, 0.0, width, 55.0));
    }
}

#[test]
fn fit_constraints_convert_negative_scale_and_swapped_axes_but_not_skew() {
    let stages = pipeline(&[
        Offset {
            main: 4.0,
            cross: 0.0,
        },
        Size(
            PlacementSize::MATCH_ANCHOR_WIDTH
                | PlacementSize::FIT_AVAILABLE_MAIN
                | PlacementSize::FIT_AVAILABLE_CROSS,
        ),
        Arrow { padding: 0.0 },
        shift(true, false),
    ])
    .try_with_margin(8.0)
    .unwrap();
    let mut input = virtual_input(Rect::new(60.0, 40.0, 50.0, 20.0), VIEWPORT, [30.0, 15.0]);
    input.reference_layout_width = Some(23.0);
    for (matrix, caps, edge) in [
        (
            Homography2d([[-2.0, 0.0, 0.0], [0.0, -4.0, 0.0], [120.0, 60.0, 1.0]]),
            [Some(92.0), Some(22.0)],
            Below,
        ),
        (
            Homography2d([
                [-8.74e-8, 2.0, 0.0],
                [-4.0, -1.748e-7, 0.0],
                [120.0, 0.0, 1.0],
            ]),
            [Some(44.0), Some(46.0)],
            Left,
        ),
    ] {
        input.local_to_collision = Some(matrix);
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!(plan.available_size(), [184.0, 88.0]);
        for (cap, expected) in plan.constraints().max.into_iter().zip(caps) {
            close(cap.unwrap(), expected.unwrap());
        }
        assert_eq!(plan.constraints().width, Some(23.0));
        let placed = FloatingEngine::finish(&plan, [23.0, 15.0])
            .placed()
            .unwrap();
        assert_eq!(placed.fit_status(), FitStatus::Applied);
        assert_eq!(placed.arrow.unwrap().edge, edge);
        assert_eq!(placed.local_bounds().width, 23.0);
        assert_eq!(placed.bounds, placed.surface_bounds());
        close(placed.surface_bounds().x, 60.0);
        close(placed.surface_bounds().y, 64.0);
        assert!(inside(placed.surface_bounds(), VIEWPORT));
    }

    let stages = pipeline(&[Size(
        PlacementSize::FIT_AVAILABLE_MAIN | PlacementSize::FIT_AVAILABLE_CROSS,
    )]);
    for matrix in [
        COUNTEREXAMPLE,
        Homography2d([[1.0, 0.2, 0.0], [0.4, 1.0, 0.0], [0.0, 0.0, 1.0]]),
    ] {
        input.local_to_collision = Some(matrix);
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!(plan.fit_status(), FitStatus::UnsupportedProjection);
        assert_eq!(plan.constraints().max, [None; 2]);
        let placed = FloatingEngine::finish(&plan, input.natural_local)
            .placed()
            .unwrap();
        assert_eq!(
            [placed.local_bounds().width, placed.local_bounds().height],
            input.natural_local
        );
    }
}

#[test]
fn virtual_reference_width_is_measured_in_the_popup_plane() {
    let reference = Rect::new(20.0, 20.0, 30.0, 10.0);
    let scale = Homography2d([[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    for size in [
        PlacementSize::MATCH_ANCHOR_WIDTH,
        PlacementSize::MIN_ANCHOR_WIDTH,
    ] {
        let stages = pipeline(&[Size(size)]);
        for (transform, expected) in [
            (None, 30.0),
            (Some(Homography2d::IDENTITY), 30.0),
            (Some(scale), 15.0),
        ] {
            let mut input = virtual_input(reference, VIEWPORT, [5.0, 10.0]);
            input.local_to_collision = transform;
            let plan = FloatingEngine::resolve(input, &stages);
            assert_eq!(
                plan.constraints().width,
                Some(expected),
                "{size:?}, {transform:?}"
            );
            let placed = FloatingEngine::finish(&plan, [expected, 10.0])
                .placed()
                .unwrap();
            assert_eq!(placed.bounds.width, 30.0);
        }
    }
}

#[test]
fn perspective_width_matching_unprojects_the_virtual_horizontal_edge() {
    let mut input = virtual_input(Rect::new(0.0, 8.0, 4.0, 0.0), VIEWPORT, [5.0, 10.0]);
    for size in [
        PlacementSize::MATCH_ANCHOR_WIDTH,
        PlacementSize::MIN_ANCHOR_WIDTH,
    ] {
        let stages = pipeline(&[Size(size)]);
        input.local_to_collision = Some(RECEDING_Y);
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!(plan.fit_status(), FitStatus::Applied);
        assert_eq!(plan.constraints().width, Some(8.0));
        let placed = FloatingEngine::finish(&plan, [8.0, 10.0]).placed().unwrap();
        assert_eq!(placed.local_bounds().width, 8.0);
        assert_eq!(placed.bounds.width, 4.0);

        for transform in [
            Homography2d([[0.0; 3]; 3]),
            Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, 1.0 / 8.0], [0.0, 0.0, 1.0]]),
        ] {
            input.local_to_collision = Some(transform);
            let plan = FloatingEngine::resolve(input, &stages);
            assert_eq!(plan.fit_status(), FitStatus::UnsupportedProjection);
            assert_eq!(plan.constraints().width, None);
        }
    }
}

#[test]
fn legacy_resize_maps_collision_axes_and_scale_to_local_caps() {
    let viewport = Rect::new(0.0, 0.0, 100.0, 80.0);
    for (adjustments, transform, max) in [
        (
            Adjust::RESIZE_X,
            Homography2d([[2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]),
            [Some(50.0), None],
        ),
        (
            Adjust::RESIZE_Y,
            Homography2d([[0.0, 2.0, 0.0], [-4.0, 0.0, 0.0], [80.0, 0.0, 1.0]]),
            [Some(40.0), None],
        ),
    ] {
        let stages = PlacementPipeline::from_legacy_placement(
            Placement {
                adjustments,
                ..Placement::default()
            },
            PlacementSize::empty(),
            false,
        );
        let mut input = point_input([0.0, 0.0], viewport, [80.0, 10.0]);
        input.local_to_collision = Some(transform);
        let plan = FloatingEngine::resolve(input, &stages);
        assert_eq!(plan.constraints().max, max);
    }
}

fn projective_input() -> GeometryInput {
    let mut input = virtual_input(Rect::new(36.0, 120.0, 0.0, 0.0), VIEWPORT, [20.0, 12.0]);
    input.local_to_collision = Some(COUNTEREXAMPLE);
    input
}

#[test]
fn projective_flip_scores_the_corners_at_each_attachment() {
    let mut input = point_input([0.0, 64.0], SQUARE_VIEW, [8.0, 32.0]);
    input.local_to_collision = Some(Y_PERSPECTIVE);
    let stages = pipeline(&[Flip {
        cross_axis: false,
        fallback: FallbackStrategy::OppositeOnly,
    }]);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!((plan.side(), plan.align()), (Above, PlacementAlign::Start));
    let placed = FloatingEngine::finish(&plan, input.natural_local)
        .placed()
        .unwrap();
    assert_eq!(placed.local_bounds(), Rect::new(0.0, 0.0, 8.0, 32.0));
    assert_eq!(placed.bounds, Rect::new(0.0, 0.0, 16.0, 64.0));
    assert_projected_inside(Y_PERSPECTIVE, placed.local_bounds(), SQUARE_VIEW);

    input.target = PlacementTarget::Point([0.0, 60.0]);
    input.natural_local = [8.0, 16.0];
    assert!(place(input, &pipeline(&[])).overflowed_viewport());
    let placed = place(input, &stages);
    assert_eq!(placed.side, Above);
    assert_projected_inside(Y_PERSPECTIVE, placed.local_bounds(), SQUARE_VIEW);
}

#[test]
fn perspective_flip_keeps_a_fitting_top_start_flush_with_the_anchor() {
    let viewport = Rect::new(0.0, 10.0, 64.0, 5.0);
    let mut input = point_input([0.0, 12.0], viewport, [4.0, 16.0]);
    input.placement = A::TopStart;
    input.local_to_collision = Some(RECEDING_Y);
    let stages = pipeline(&[Flip {
        cross_axis: false,
        fallback: FallbackStrategy::OppositeOnly,
    }]);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!((plan.side(), plan.align()), (Above, PlacementAlign::Start));
    let placed = FloatingEngine::finish(&plan, input.natural_local)
        .placed()
        .unwrap();
    assert_eq!(placed.side, Above);
    assert_eq!(placed.local_bounds(), Rect::new(0.0, 32.0, 4.0, 16.0));
    assert_projected_inside(RECEDING_Y, placed.local_bounds(), viewport);
    assert_eq!(RECEDING_Y.point([0.0, 48.0]), Some([0.0, 12.0]));
    assert_eq!(RECEDING_Y.point([4.0, 48.0]), Some([1.0, 12.0]));
    assert!(!placed.overflowed_viewport());
}

#[test]
fn perspective_cross_axis_flip_scores_exact_projected_alignment() {
    let viewport = Rect::new(6.0, 10.0, 4.0, 5.0);
    let mut input = point_input([6.0, 12.0], viewport, [4.0, 16.0]);
    input.placement = A::TopStart;
    input.local_to_collision = Some(RECEDING_Y);
    let stages = pipeline(&[Flip {
        cross_axis: true,
        fallback: FallbackStrategy::OppositeOnly,
    }]);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!((plan.side(), plan.align()), (Above, PlacementAlign::Start));
    let placed = FloatingEngine::finish(&plan, input.natural_local)
        .placed()
        .unwrap();
    assert_eq!(placed.side, Above);
    assert_eq!(placed.local_bounds(), Rect::new(24.0, 32.0, 4.0, 16.0));
    assert_eq!(placed.bounds.x, 6.0);
    assert_eq!(RECEDING_Y.point([24.0, 48.0]), Some([6.0, 12.0]));
    assert_projected_inside(RECEDING_Y, placed.local_bounds(), viewport);
    assert!(!placed.overflowed_viewport());

    input.viewport = Rect::new(5.0, 10.0, 4.0, 5.0);
    for (placement, x) in [(A::TopEnd, 8.0), (A::Top, 6.5)] {
        input.placement = placement;
        input.target = PlacementTarget::Point([x, 12.0]);
        let placed = place(input, &stages);
        assert_eq!(placed.side, Above);
        assert_eq!(placed.local_bounds(), Rect::new(20.0, 32.0, 4.0, 16.0));
        assert_eq!(placed.bounds.x, 5.0);
        assert_eq!(placed.bounds.width, 3.0);
        assert_projected_inside(RECEDING_Y, placed.local_bounds(), input.viewport);
    }

    let receding_x = Homography2d([[1.0, 0.0, 1.0 / 16.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let viewport = Rect::new(8.0, 2.0, 4.0, 10.0);
    let mut input = point_input([10.0, 12.0], viewport, [32.0, 16.0]);
    input.placement = A::Top;
    input.local_to_collision = Some(receding_x);
    let placed = place(input, &stages);
    assert_eq!(placed.side, Above);
    assert_eq!(placed.local_bounds(), Rect::new(16.0, 8.0, 32.0, 16.0));
    assert_eq!(placed.bounds, viewport);
    assert_projected_inside(receding_x, placed.local_bounds(), viewport);
}

#[test]
fn projective_shift_can_fit_along_only_the_permitted_axis() {
    let mut input = point_input([100.0, 0.0], SQUARE_VIEW, [32.0, 8.0]);
    input.local_to_collision = Some(X_PERSPECTIVE);
    let placed = place(input, &pipeline(&[shift(true, false)]));
    assert_eq!(placed.local_bounds().y, 0.0);
    assert_eq!(placed.bounds.y, 0.0);
    assert_projected_inside(X_PERSPECTIVE, placed.local_bounds(), SQUARE_VIEW);
}

#[test]
fn single_axis_shift_finds_a_representable_origin_on_the_collision_lock() {
    let viewport = Rect::new(-10.0, 80.0, 540.0, 160.0);
    let mut input = point_input([0.0, 20.0], viewport, [1.0; 2]);
    input.local_to_collision = Some(LARGE_SHEAR);
    let witness = [-403_976.22, 394_760.03];
    assert_eq!(LARGE_SHEAR.point(witness), Some([0.0, 148.5]));

    let placed = place(input, &pipeline(&[shift(false, true)]));
    let local = placed.local_bounds();
    assert_eq!(LARGE_SHEAR.point([local.x, local.y]), Some([0.0, 148.5]));
    assert_eq!(placed.bounds.x, 0.0);
    assert_projected_inside(LARGE_SHEAR, local, viewport);
    assert!(!placed.overflowed_viewport());
}

#[test]
fn single_axis_shift_recovers_a_seed_on_the_view_plane() {
    let mut input = point_input([0.0, 0.0], SQUARE_VIEW, [32.0, 8.0]);
    input.local_to_collision = Some(X_PERSPECTIVE);
    input.local_origin = [64.0, 0.0];
    assert_eq!(X_PERSPECTIVE.point(input.local_origin), None);

    let stages = pipeline(&[shift(true, false)]);
    let placed = place(input, &stages);
    assert_eq!(placed.bounds, Rect::new(0.0, 0.0, 64.0, 16.0));
    assert_eq!(placed.bounds.y, 0.0);
    assert_projected_inside(X_PERSPECTIVE, placed.local_bounds(), SQUARE_VIEW);
    assert!(!placed.overflowed_viewport());

    input.natural_local[1] = 200.0;
    let overflow = place(input, &stages);
    assert_eq!(overflow.bounds.y, 0.0);
    assert_eq!(overflow.local_bounds().height, 200.0);
    assert!(overflow.overflowed_viewport());
}

#[test]
fn single_axis_shift_locks_collision_y_through_a_quarter_turn() {
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    let rotation = Homography2d([[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [100.0, 0.0, 1.0]]);
    let mut input = point_input([95.0, 50.0], viewport, [20.0, 10.0]);
    input.local_to_collision = Some(rotation);
    let before = place(input, &pipeline(&[]));
    assert_eq!(before.bounds, Rect::new(95.0, 50.0, 10.0, 20.0));
    let placed = place(input, &pipeline(&[shift(true, false)]));
    assert_eq!(placed.local_bounds(), Rect::new(50.0, 0.0, 20.0, 10.0));
    assert_eq!(placed.bounds, Rect::new(90.0, 50.0, 10.0, 20.0));
    assert_projected_inside(rotation, placed.local_bounds(), viewport);
}

#[test]
fn untethered_shift_keeps_a_projectable_box_when_full_containment_is_impossible() {
    let mut input = point_input([100.0, 0.0], SQUARE_VIEW, [32.0, 200.0]);
    input.local_to_collision = Some(X_PERSPECTIVE);
    assert_eq!(
        X_PERSPECTIVE.bounds(Rect::new(0.0, 0.0, 32.0, 200.0)),
        Some(Rect::new(0.0, 0.0, 64.0, 400.0))
    );
    let placed = place(input, &pipeline(&[shift(true, true)]));
    assert_finite(placed);
    assert!(placed.overflowed_viewport());
    assert_eq!(placed.local_bounds().height, 200.0);
    for corner in corners(placed.local_bounds()) {
        assert!(X_PERSPECTIVE.point(corner).is_some(), "{corner:?}");
    }
}

#[test]
fn projective_two_axis_shift_fits_with_the_tether_enabled() {
    let mut input = point_input([100.0, 0.0], SQUARE_VIEW, [32.0, 8.0]);
    input.local_to_collision = Some(X_PERSPECTIVE);
    let stages = pipeline(&[Shift {
        padding: 0.0,
        along_edge: true,
        normal_to_edge: true,
        limit_to_anchor: true,
    }]);
    let placed = place(input, &stages);
    assert!(placed.bounds.contains(100.0, 0.0));
    assert_projected_inside(X_PERSPECTIVE, placed.local_bounds(), SQUARE_VIEW);

    input.target = PlacementTarget::Point([120.0; 2]);
    let untethered = place(input, &pipeline(&[shift(true, true)]));
    assert!(!untethered.bounds.contains(120.0, 120.0));
    let tethered = place(input, &stages);
    assert!(tethered.bounds.contains(120.0, 120.0));
    assert_projected_inside(X_PERSPECTIVE, tethered.local_bounds(), SQUARE_VIEW);
}

#[test]
fn legacy_slide_axes_can_recover_an_unprojectable_seed() {
    for (point, size, transform, seed, adjustments, locked_axis) in [
        (
            [100.0, 0.0],
            [32.0, 8.0],
            X_PERSPECTIVE,
            [40.0, 0.0],
            Adjust::SLIDE_X,
            1,
        ),
        (
            [0.0, 100.0],
            [8.0, 32.0],
            Y_PERSPECTIVE,
            [0.0, 40.0],
            Adjust::SLIDE_Y,
            0,
        ),
    ] {
        let mut input = point_input(point, SQUARE_VIEW, size);
        input.local_origin = seed;
        input.local_to_collision = Some(transform);
        let stages = PlacementPipeline::from_legacy_placement(
            Placement {
                adjustments,
                ..Placement::default()
            },
            PlacementSize::empty(),
            false,
        );
        let placed = place(input, &stages);
        let local = placed.local_bounds();
        assert_eq!([local.x, local.y][locked_axis], 0.0);
        assert_projected_inside(transform, local, SQUARE_VIEW);
    }
}

#[test]
fn projected_arrow_uses_the_edge_actually_facing_the_reference() {
    let mut input = virtual_input(Rect::new(0.0, 0.0, 16.0, 0.0), VIEWPORT, [32.0; 2]);
    input.local_to_collision = Some(Homography2d([
        [1.0, 0.0, 1.0 / 32.0],
        [2.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ]));
    let arrow = place(input, &pipeline(&[Arrow { padding: 0.0 }]))
        .arrow
        .unwrap();
    assert_eq!(arrow.edge, Above);
    assert!((arrow.offset - 32.0 / 3.0).abs() < 1e-3, "{arrow:?}");
}

#[test]
fn identity_projection_uses_the_same_arrow_as_untransformed_placement() {
    let mut input = virtual_input(Rect::new(40.0, 50.0, 20.0, 0.0), VIEWPORT, [20.0, 10.0]);
    let stages = pipeline(&[
        Offset {
            main: -20.0,
            cross: 0.0,
        },
        Arrow { padding: 0.0 },
    ]);
    let untransformed = place(input, &stages);
    input.local_to_collision = Some(Homography2d::IDENTITY);
    let projected = place(input, &stages);
    assert_eq!(untransformed.arrow, projected.arrow);
    assert_eq!(
        untransformed.arrow,
        Some(ArrowLayout {
            edge: Below,
            offset: 10.0
        })
    );
}

fn diamond_input() -> GeometryInput {
    let mut input = point_input([0.0, 0.0], VIEWPORT, [10.0; 2]);
    input.local_to_collision = Some(Homography2d([
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
        [10.0, 0.0, 1.0],
    ]));
    input
}

#[test]
fn hide_rejects_a_clip_in_the_empty_corner_of_a_projected_bounds() {
    let mut input = diamond_input();
    input.reference_clip = Some(Rect::new(0.0, 0.0, 2.0, 2.0));
    let placed = place(input, &pipeline(&[Hide]));
    assert_eq!(placed.bounds, Rect::new(0.0, 0.0, 20.0, 20.0));
    assert_eq!(
        placed.visibility(),
        PlacementVisibility {
            reference_hidden: false,
            escaped: true
        }
    );
    input.reference_clip = Some(Rect::new(9.0, 0.0, 2.0, 2.0));
    assert!(!place(input, &pipeline(&[Hide])).visibility().escaped);
}

#[test]
fn tree_adapter_distinguishes_disjoint_ancestor_clips_from_no_clip() {
    use fret_core::layout::{AxisSizing, ContainerTopology};

    let mut tree = UiTree::new();
    let box_style = |left, top, width, height| {
        NodeStyle::default().with(|style| {
            style.topology = Some(ContainerTopology::Stack);
            style.offset_x = Some(Length::Px(left));
            style.offset_y = Some(Length::Px(top));
            style.w = Some(AxisSizing::Fixed(Length::Px(width)));
            style.h = Some(AxisSizing::Fixed(Length::Px(height)));
        })
    };
    let surface = tree.spawn(NodeKind::Box, box_style(0.0, 0.0, 100.0, 100.0));
    let left = tree
        .spawn_child(
            surface,
            NodeKind::Box,
            box_style(0.0, 0.0, 30.0, 80.0).with(|style| style.clip_children = true),
        )
        .unwrap();
    let right = tree
        .spawn_child(
            left,
            NodeKind::Box,
            box_style(40.0, 0.0, 30.0, 80.0).with(|style| style.clip_children = true),
        )
        .unwrap();
    let caret = tree
        .spawn_child(right, NodeKind::Box, box_style(5.0, 15.0, 0.0, 10.0))
        .unwrap();
    let popup = tree.spawn(NodeKind::Box, box_style(0.0, 0.0, 16.0, 10.0));
    let mut request = OpenPresentation::surface(surface, Layer::new(popup, LayerKind::Persistent));
    request.floating = Some(FloatingSpec {
        pipeline: pipeline(&[Hide]),
        ..FloatingSpec::new(PlacementTarget::Anchor(caret), A::BottomStart)
    });
    tree.open_presentation(request).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));

    assert_eq!(
        tree.visual_bounds(caret),
        Some(Rect::new(45.0, 15.0, 0.0, 10.0))
    );
    let placed = tree.layer_placement(popup).unwrap();
    assert!(placed.visibility().reference_hidden);
    assert!(placed.visibility().escaped);
    assert!(!placed.overflowed_viewport());
}

#[test]
fn surface_projection_uses_only_the_four_true_collision_corners() {
    let mut input = diamond_input();
    input.collision_to_surface = Some(Homography2d([
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [0.0, 0.0, -5.0],
    ]));
    let placed = place(input, &pipeline(&[]));
    assert_eq!(placed.bounds, Rect::new(0.0, 0.0, 20.0, 20.0));
    assert_eq!(placed.surface_bounds(), Rect::new(0.0, 0.0, 2.0, 2.0));
    assert!(!placed.overflowed_viewport());
}

#[test]
fn composed_depth_must_be_in_front_of_the_near_plane() {
    let mut input = point_input([0.0, 0.0], VIEWPORT, [20.0, 10.0]);
    let scaled_identity = Homography2d(
        Homography2d::IDENTITY
            .0
            .map(|column| column.map(|value| value / 128.0)),
    );
    let stages = pipeline(&[]);
    for (local, surface) in [(Some(scaled_identity), None), (None, Some(scaled_identity))] {
        input.local_to_collision = local;
        input.collision_to_surface = surface;
        assert_eq!(
            place(input, &stages).surface_bounds(),
            Rect::new(0.0, 0.0, 20.0, 10.0)
        );
    }
    input.local_to_collision = Some(scaled_identity);
    input.collision_to_surface = Some(scaled_identity);
    let plan = FloatingEngine::resolve(input, &stages);
    assert_eq!(
        FloatingEngine::finish(&plan, input.natural_local).status,
        PlacementStatus::Unprojectable
    );
}

#[test]
fn projection_and_shift_preserve_small_extents_at_large_local_origins() {
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    let left = 16_777_216.0;
    let transform = Homography2d([
        [128.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [-128.0 * left, 0.0, 1.0],
    ]);
    let mut input = point_input([0.0, 0.0], viewport, [1.0, 10.0]);
    input.local_to_collision = Some(transform);
    for stages in [pipeline(&[]), pipeline(&[shift(true, true)])] {
        let placed = place(input, &stages);
        assert_eq!(placed.bounds.width, 128.0);
        assert_eq!(transform.bounds(placed.local_bounds()), Some(placed.bounds));
        assert!(placed.overflowed_viewport());
    }
}

fn thin_fit_input() -> GeometryInput {
    let mut input = point_input(
        [0.0, 3170.0],
        Rect::new(0.0, 0.0, 320.0, 4096.0),
        [1.0 / 64.0; 2],
    );
    input.local_to_collision = Some(THIN_FIT);
    input
}

#[test]
fn projective_shift_finds_a_representable_origin_on_a_thin_fit() {
    let input = thin_fit_input();
    assert_projected_inside(
        THIN_FIT,
        Rect::new(-5889.0, 3171.0, 1.0 / 64.0, 1.0 / 64.0),
        input.viewport,
    );
    let placed = place(input, &pipeline(&[shift(true, true)]));
    assert_projected_inside(THIN_FIT, placed.local_bounds(), input.viewport);
    assert!(!placed.overflowed_viewport());
}

#[test]
fn thin_fit_search_reaches_representable_slices_beyond_the_nearest_vertices() {
    let transform = LARGE_SHEAR;
    let viewport = Rect::new(0.0, 0.0, 520.0, 126.0);
    let witness = Rect::new(-403_968.0, 394_752.0, 1.0, 1.0);
    assert_eq!(
        transform.bounds(witness),
        Some(Rect::new(0.0, 20.0, 520.0, 16.0))
    );
    let mut input = point_input([0.0, 80.0], viewport, [1.0; 2]);
    input.local_to_collision = Some(transform);
    let stages = pipeline(&[shift(true, true)]);
    let allocations = measure(|| {
        let placed = black_box(place(black_box(input), &stages));
        assert_projected_inside(transform, placed.local_bounds(), viewport);
        assert!(!placed.overflowed_viewport());
    });
    assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
}

#[test]
fn widening_a_thin_fit_retains_an_exact_representable_origin_without_allocating() {
    let stages = pipeline(&[shift(true, true)]);
    for (viewport, witness, projection) in [
        (
            Rect::new(0.0, 0.0, 520.0, 2200.0),
            Rect::new(-403_968.0, 394_752.0, 1.0, 1.0),
            Rect::new(0.0, 20.0, 520.0, 16.0),
        ),
        (
            Rect::new(1.0 / 64.0, 0.0, 520.0 + 1.0 / 32.0, 2200.0),
            Rect::new(-403_969.38, 394_753.34, 1.0, 1.0),
            Rect::new(1.0 / 32.0, 41.5, 520.0, 16.0),
        ),
        (
            Rect::new(-f32::MIN_POSITIVE, 0.0, 520.0_f32.next_up(), 2200.0),
            Rect::new(-403_968.0, 394_752.0, 1.0, 1.0),
            Rect::new(0.0, 20.0, 520.0, 16.0),
        ),
    ] {
        assert_eq!(LARGE_SHEAR.bounds(witness), Some(projection));
        let mut input = point_input([0.0, 80.0], viewport, [1.0; 2]);
        input.local_to_collision = Some(LARGE_SHEAR);
        let allocations = measure(|| {
            let placed = black_box(place(black_box(input), &stages));
            assert_projected_inside(LARGE_SHEAR, placed.local_bounds(), viewport);
            assert_eq!(
                (placed.bounds.x, placed.bounds.width),
                (projection.x, 520.0)
            );
            assert!(!placed.overflowed_viewport());
        });
        assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
    }
}

#[test]
fn perspective_single_axis_shift_preserves_centered_projection_across_depth() {
    let viewport = Rect::new(20.0, 8.0, 12.0, 4.0);
    let mut input = point_input([26.0, 0.0], viewport, [4.0, 16.0]);
    input.placement = A::Bottom;
    input.local_to_collision = Some(RECEDING_Y);
    let stages = pipeline(&[shift(false, true)]);
    let placed = place(input, &stages);
    assert!(!placed.overflowed_viewport(), "{placed:?}");
    let projected = RECEDING_Y.bounds(placed.local_bounds()).unwrap();
    close(projected.x + projected.width * 0.5, 26.0);
    assert_projected_inside(RECEDING_Y, placed.local_bounds(), viewport);

    // Near-affine perspective depth coefficient still finds exact representable centered lattice point.
    let tiny_depth = Homography2d([
        [257.0, 0.0, 0.0],
        [263.0, 16.0, 2.0_f32.powi(-90)],
        [0.0, -6_316_012.0, 1.0],
    ]);
    let tall_view = Rect::new(0.0, 80.0, 520.0, 2120.0);
    let mut lattice_input = point_input([260.0, 80.0], tall_view, [1.0, 1.0]);
    lattice_input.placement = A::Bottom;
    lattice_input.local_to_collision = Some(tiny_depth);
    let lattice_placed = place(lattice_input, &stages);
    assert!(!lattice_placed.overflowed_viewport(), "{lattice_placed:?}");
    let lattice_proj = tiny_depth.bounds(lattice_placed.local_bounds()).unwrap();
    close(lattice_proj.x + lattice_proj.width * 0.5, 260.0);
    assert_projected_inside(tiny_depth, lattice_placed.local_bounds(), tall_view);
}

#[test]
fn projective_shift_rounds_the_far_endpoint_away_from_the_near_plane() {
    let transform = Homography2d([[1e-6, 0.0, -1.0 / 64.0], [0.0, 1e-6, 0.0], [0.0, 0.0, 0.5]]);
    let width = 31.993_6;
    let viewport = Rect::new(-1.0, 0.0, 2.0, 1.0);
    assert!(transform.point([width, 0.0]).is_none());
    assert_projected_inside(transform, Rect::new(-2e-6, 0.0, width, 1.0), viewport);
    let mut input = point_input([0.0, 0.0], viewport, [width, 1.0]);
    input.local_to_collision = Some(transform);
    let placed = place(input, &pipeline(&[shift(true, true)]));
    let local = placed.local_bounds();
    assert_eq!(local.width, width);
    assert!(local.x + local.width < width, "{local:?}");
    assert_projected_inside(transform, local, viewport);
}

#[test]
fn exact_projective_clamp_finds_the_nearest_local_origin_on_the_feasible_edge() {
    let mut input = projective_input();
    // At local (75, 70) the projected left edge is 28.8 and the arrow still aims at x = 36.
    input.target = PlacementTarget::Rect(Rect::new(28.8, 120.0, 14.4, 0.0));
    let unclamped = place(input, &pipeline(&[]));
    close(unclamped.local_bounds().x, 75.0);
    close(unclamped.local_bounds().y, 70.0);
    assert!(unclamped.overflowed_viewport());
    let placed = place(
        input,
        &pipeline(&[shift(true, true), Arrow { padding: 2.0 }, Hide]),
    );
    let local = placed.local_bounds();
    close(local.x, 160.0 / 1.8 - 20.0);
    close(local.y, 70.0);
    assert_eq!(placed.available_size, [200.0, 40.0]);
    assert_eq!(placed.bounds, placed.surface_bounds());
    assert!(!placed.overflowed_viewport());
    for corner in corners(local) {
        let [x, y] = COUNTEREXAMPLE.point(corner).unwrap();
        assert!(
            VIEWPORT.contains(x, y),
            "{local:?} maps outside the viewport at {x}, {y}"
        );
    }
    let arrow = placed.arrow.unwrap();
    assert_eq!(arrow.edge, Left);
    assert!((2.0..=10.0).contains(&arrow.offset));
    close(
        COUNTEREXAMPLE
            .point([local.x, local.y + arrow.offset])
            .unwrap()[0],
        36.0,
    );
    assert_eq!(
        placed.transform_origin(),
        [0.0, arrow.offset / local.height]
    );
}

#[test]
fn seeded_projective_fits_keep_every_corner_inside_after_surface_translation() {
    let stages = pipeline(&[shift(true, true), Hide]);
    let mut seed = 0xd19a_e60f_u32;
    for _ in 0..128 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let distance = 128.0 + (seed >> 24) as f32;
        let size = [20.0 + (seed & 15) as f32, 7.0 + ((seed >> 8) & 7) as f32];
        let reference = Rect::new(36.0 + ((seed >> 16) & 7) as f32, 118.0, 0.0, 12.0);
        let transform = Homography2d([
            [0.0, 1.0, -distance.recip()],
            [-1.0, 0.0, 0.0],
            [100.0, 0.0, 1.0],
        ]);
        let witness = Rect::new(0.0, 60.0, size[0], size[1]);
        for corner in corners(witness) {
            let [x, y] = transform.point(corner).unwrap();
            assert!(VIEWPORT.contains(x, y));
        }
        let mut input = virtual_input(reference, VIEWPORT, size);
        input.local_to_collision = Some(transform);
        let original = place(input, &stages);
        let translation = [-321.0, 65.0];
        let transform =
            Homography2d::from_affine(Affine2d::translation(translation)).compose(transform);
        input.target = PlacementTarget::Rect(reference.translated(translation));
        input.viewport = VIEWPORT.translated(translation);
        input.local_to_collision = Some(transform);
        let translated = place(input, &stages);
        close(translated.local_bounds().x, original.local_bounds().x);
        close(translated.local_bounds().y, original.local_bounds().y);
        assert!(
            !translated.overflowed_viewport(),
            "{input:?} -> {translated:?}"
        );
        assert_eq!(translated.visibility(), PlacementVisibility::default());
        for corner in corners(translated.local_bounds()) {
            let [x, y] = transform.point(corner).unwrap();
            assert!(
                input.viewport.contains(x, y),
                "{input:?} at {corner:?} maps to {x}, {y}"
            );
        }
    }
}

#[test]
fn projection_status_distinguishes_pending_crossing_and_valid_overflow() {
    let empty = pipeline(&[]);
    let input = GeometryInput::new(
        NodeId::default(),
        PlacementTarget::Anchor(NodeId::default()),
        VIEWPORT,
        [20.0, 12.0],
    );
    assert_eq!(
        FloatingEngine::finish(&FloatingEngine::resolve(input, &empty), input.natural_local).status,
        PlacementStatus::Pending
    );
    for (transform, seed) in [
        (COUNTEREXAMPLE, [190.0, 0.0]),
        (Homography2d([[0.0; 3]; 3]), [0.0; 2]),
        (
            Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]]),
            [0.0; 2],
        ),
        (
            Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, f32::NAN, 1.0]]),
            [0.0; 2],
        ),
    ] {
        let mut input = projective_input();
        input.local_to_collision = Some(transform);
        input.local_origin = seed;
        assert_eq!(
            FloatingEngine::finish(&FloatingEngine::resolve(input, &empty), input.natural_local)
                .status,
            PlacementStatus::Unprojectable
        );
    }
    let mut input = projective_input();
    input.natural_local = [120.0, 12.0];
    let placed = place(input, &pipeline(&[shift(true, true)]));
    assert!(placed.overflowed_viewport());
    assert_eq!(placed.local_bounds().width, 120.0);
    for corner in corners(placed.local_bounds()) {
        assert!(COUNTEREXAMPLE.point(corner).is_some());
    }
    input.natural_local = [20.0, 12.0];
    input.local_origin = [190.0, 0.0];
    let recovered = place(input, &pipeline(&[shift(true, true)]));
    assert!(inside(recovered.surface_bounds(), VIEWPORT));
}

#[test]
fn hide_uses_closed_overlap_for_carets_and_points_and_keeps_three_signals_distinct() {
    let clip = Rect::new(20.0, 20.0, 20.0, 20.0);
    let stages = pipeline(&[Hide, Arrow { padding: 200.0 }]);
    for (reference, hidden) in [
        (Rect::new(40.0, 40.0, 0.0, 0.0), false),
        (Rect::new(40.0, 17.0, 0.0, 12.0), false),
        (Rect::new(30.0, 10.0, 0.0, 10.0), false),
        (Rect::new(8.0, 40.0, 20.0, 0.0), false),
        (Rect::new(40.01, 17.0, 0.0, 12.0), true),
        (Rect::new(30.0, 1.0, 0.0, 10.0), true),
        (Rect::new(40.0, 30.0, 2.0, 2.0), true),
    ] {
        let mut input = virtual_input(reference, VIEWPORT, [0.0, 0.0]);
        input.reference_clip = Some(clip);
        let placed = place(input, &stages);
        assert_eq!(
            placed.visibility().reference_hidden,
            hidden,
            "{reference:?}"
        );
        assert_eq!(placed.arrow.unwrap().offset, 0.0);
        assert_eq!(placed.transform_origin(), [0.5; 2]);
    }
    let mut input = virtual_input(Rect::new(20.0, 30.0, 10.0, 10.0), VIEWPORT, [20.0, 8.0]);
    input.reference_clip = Some(clip);
    let popup = place(input, &stages);
    assert_eq!(
        popup.visibility(),
        PlacementVisibility {
            reference_hidden: false,
            escaped: true
        }
    );
    assert!(!popup.overflowed_viewport());
    assert_eq!(popup.arrow.unwrap().offset, 10.0);
    input.surface_viewport = Some(Rect::new(0.0, 0.0, 25.0, 160.0));
    input.placement = A::TopStart;
    let popup = place(input, &stages);
    assert_eq!(popup.visibility(), PlacementVisibility::default());
    assert!(popup.overflowed_viewport());
    input.natural_local = [0.0, 8.0];
    input.placement = A::BottomStart;
    assert!(!place(input, &stages).visibility().escaped);
}

#[test]
fn legacy_placement_agrees_with_the_pre_refactor_oracle_for_all_adjustments() {
    let cases = [
        (
            Rect::new(-20.0, 70.0, 10.0, 10.0),
            [20.0, 30.0],
            Rect::new(-100.0, 15.0, 100.0, 80.0),
            5.0,
            2.0,
        ),
        (
            Rect::new(-140.0, -23.0, 20.0, 9.0),
            [175.0, 118.0],
            Rect::new(-280.0, -125.0, 151.0, 89.0),
            8.0,
            -1.0,
        ),
        (
            Rect::new(178.0, 115.0, 16.0, 10.0),
            [60.0, 40.0],
            Rect::new(0.0, 0.0, 200.0, 140.0),
            8.0,
            4.0,
        ),
        (
            Rect::new(35.0, 90.0, 0.0, 20.0),
            [19.5, 20.5],
            Rect::new(2.0, 1.0, 50.0, 100.0),
            -2.0,
            3.0,
        ),
        (
            Rect::new(40.0, 80.0, -10.0, 0.0),
            [-45.0, 0.0],
            Rect::new(-25.0, 15.0, -5.0, 0.0),
            8.0,
            -4.0,
        ),
        (
            Rect::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 10.0),
            [f32::INFINITY, f32::NAN],
            Rect::new(-35.0, f32::NAN, f32::INFINITY, 0.0),
            f32::INFINITY,
            f32::NAN,
        ),
    ];
    for (anchor, size, viewport, margin, gap) in cases {
        for bits in 0..64 {
            for side in [Above, Below, Left, Right] {
                for align in [
                    PlacementAlign::Start,
                    PlacementAlign::Center,
                    PlacementAlign::End,
                ] {
                    let rule = Placement {
                        side,
                        align,
                        gap,
                        margin,
                        adjustments: Adjust::from_bits(bits).unwrap(),
                    };
                    assert_eq!(
                        compute_placement(anchor, size, viewport, rule),
                        legacy_oracle(anchor, size, viewport, rule),
                        "{bits:06b} {side:?} {align:?}"
                    );
                }
            }
        }
    }
}

fn legacy_oracle(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    rule: Placement,
) -> (Rect, PlacementSide) {
    let number = |value: f32| if value.is_finite() { value } else { 0.0 };
    let axes = |rect: Rect| {
        [
            [number(rect.x), number(rect.width).max(0.0)],
            [number(rect.y), number(rect.height).max(0.0)],
        ]
    };
    let area = axes(viewport).map(|[start, span]| {
        let margin = number(rule.margin).clamp(0.0, span * 0.5);
        [start + margin, span - 2.0 * margin]
    });
    let size = std::array::from_fn::<_, 2, _>(|axis| {
        let natural = number(size[axis]).max(0.0);
        if rule.adjustments.bits() & (16 << axis) != 0 {
            natural.min(area[axis][1])
        } else {
            natural
        }
    });
    let main = usize::from(matches!(rule.side, Above | Below));
    let cross = 1 - main;
    let reference = axes(anchor);
    let overflow = |axis: usize, origin: f32| {
        let [start, extent] = area[axis];
        (start - origin).max(0.0) + (origin + size[axis] - start - extent).max(0.0)
    };
    let [start, span] = reference[main];
    let near = start - size[main] - number(rule.gap);
    let far = start + span + number(rule.gap);
    let (preferred, fallback, opposite) = match rule.side {
        Above => (near, far, Below),
        Below => (far, near, Above),
        Left => (near, far, Right),
        Right => (far, near, Left),
    };
    let flips = rule.adjustments.bits();
    let mut origin = [0.0; 2];
    let side = if (flips & (1 << main)) != 0 && overflow(main, fallback) < overflow(main, preferred)
    {
        origin[main] = fallback;
        opposite
    } else {
        origin[main] = preferred;
        rule.side
    };
    let [start, span] = reference[cross];
    let fraction = match rule.align {
        PlacementAlign::Start => 0.0,
        PlacementAlign::Center => 0.5,
        PlacementAlign::End => 1.0,
    };
    let desired = start + (span - size[cross]) * fraction;
    let alternate = start + (span - size[cross]) * (1.0 - fraction);
    origin[cross] =
        if flips & (1 << cross) != 0 && overflow(cross, alternate) < overflow(cross, desired) {
            alternate
        } else {
            desired
        };
    for (axis, origin) in origin.iter_mut().enumerate() {
        let [start, span] = area[axis];
        if flips & (4 << axis) != 0 {
            *origin = origin.clamp(start, start + (span - size[axis]).max(0.0));
        }
    }
    (Rect::new(origin[0], origin[1], size[0], size[1]), side)
}

#[test]
fn seeded_placement_is_translation_invariant_mirrored_and_finds_visible_fallbacks() {
    let mut seed = 0x03e1_dbcd_u32;
    let mut sample = |max| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % max
    };
    let stages = pipeline(&[
        Flip {
            cross_axis: true,
            fallback: FallbackStrategy::BestFit,
        },
        Arrow { padding: 2.0 },
        Hide,
    ]);
    for _ in 0..512 {
        let reference = Rect::new(
            sample(205) as f32 - 5.0,
            sample(165) as f32 - 5.0,
            sample(16) as f32,
            sample(16) as f32,
        );
        let size = [sample(75) as f32 + 1.0, sample(65) as f32 + 1.0];
        let mut input = virtual_input(reference, VIEWPORT, size);
        input.placement = A::ALL[sample(12) as usize];
        let settled = place(input, &stages);
        assert_eq!(settled, place(input, &stages));
        let translation = [-300.0, 74.0];
        let translated = place(
            GeometryInput {
                target: PlacementTarget::Rect(reference.translated(translation)),
                viewport: VIEWPORT.translated(translation),
                ..input
            },
            &stages,
        );
        assert_eq!(translated.bounds, settled.bounds.translated(translation));
        assert_eq!(
            (translated.side, translated.align, translated.arrow),
            (settled.side, settled.align, settled.arrow)
        );
        assert_eq!(
            (translated.visibility(), translated.overflowed_viewport()),
            (settled.visibility(), settled.overflowed_viewport())
        );

        let mirror =
            |rect: Rect| Rect::new(200.0 - rect.x - rect.width, rect.y, rect.width, rect.height);
        let mirrored = place(
            GeometryInput {
                target: PlacementTarget::Rect(mirror(reference)),
                rtl: true,
                ..input
            },
            &stages,
        );
        assert_eq!(
            mirrored.bounds,
            mirror(settled.bounds),
            "{reference:?} {:?}",
            input.placement
        );
        assert_eq!(mirrored.align, settled.align);
        let side = match settled.side {
            Left => Right,
            Right => Left,
            side => side,
        };
        assert_eq!(mirrored.side, side);
        assert_finite(settled);
        assert_finite(mirrored);

        if inside(reference, VIEWPORT) && independently_fits(reference, size) {
            assert!(inside(settled.bounds, VIEWPORT), "{input:?} -> {settled:?}");
            assert!(!settled.overflowed_viewport());
            assert!(!settled.visibility().reference_hidden);
        }
    }

    let view = Rect::new(0.0, 0.0, 20.0, 20.0);
    let mut input = virtual_input(Rect::new(10.0, 10.0, 0.0, 0.0), view, [20.0, 20.0]);
    input.placement = A::End;
    let tie = pipeline(&[Flip {
        cross_axis: false,
        fallback: FallbackStrategy::OppositeOnly,
    }]);
    assert_eq!(place(input, &tie).side, Right);
    let tie = pipeline(&[Flip {
        cross_axis: true,
        fallback: FallbackStrategy::Explicit([A::Top, A::Bottom, A::Start, A::End], 2),
    }]);
    input.placement = A::EndEnd;
    assert_eq!(place(input, &tie).side, Above);
    let reversed = pipeline(&[Flip {
        cross_axis: true,
        fallback: FallbackStrategy::Explicit([A::Bottom, A::Top, A::Start, A::End], 2),
    }]);
    assert_eq!(place(input, &reversed).side, Below);
}

fn independently_fits(reference: Rect, [width, height]: [f32; 2]) -> bool {
    let [x, y, right, bottom] = [
        reference.x,
        reference.y,
        reference.x + reference.width,
        reference.y + reference.height,
    ];
    [y - height, bottom].into_iter().any(|row| {
        [x, (x + right - width) * 0.5, right - width]
            .into_iter()
            .any(|column| inside(Rect::new(column, row, width, height), VIEWPORT))
    }) || [x - width, right].into_iter().any(|column| {
        [y, (y + bottom - height) * 0.5, bottom - height]
            .into_iter()
            .any(|row| inside(Rect::new(column, row, width, height), VIEWPORT))
    })
}

fn assert_finite(placed: PlacedLayer) {
    for rect in [
        placed.bounds,
        placed.local_bounds(),
        placed.surface_bounds(),
    ] {
        assert!(
            [rect.x, rect.y, rect.width, rect.height]
                .into_iter()
                .all(f32::is_finite)
        );
    }
    assert!(
        placed
            .anchor_point
            .into_iter()
            .chain(placed.available_size)
            .all(f32::is_finite)
    );
    assert!(
        placed
            .transform_origin()
            .into_iter()
            .all(|value| (0.0..=1.0).contains(&value))
    );
    assert!(placed.arrow.is_none_or(|arrow| arrow.offset.is_finite()));
}

#[test]
fn extreme_geometry_never_panics_or_publishes_nonfinite_fields() {
    for value in [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        -f32::MAX,
        -0.0,
        0.0,
    ] {
        let input = virtual_input(
            Rect::new(value, value, value, value),
            Rect::new(value, value, value, value),
            [value; 2],
        );
        let stages = pipeline(&[
            Offset {
                main: f32::MAX,
                cross: -f32::MAX,
            },
            Flip {
                cross_axis: true,
                fallback: FallbackStrategy::BestFit,
            },
            shift(true, true),
            Arrow { padding: f32::MAX },
            Hide,
        ])
        .try_with_margin(f32::MAX)
        .unwrap();
        assert_finite(place(input, &stages));
        let rule = Placement {
            gap: value,
            margin: value,
            ..Placement::default()
        };
        let (legacy, _) = compute_placement(
            Rect::new(value, value, value, value),
            [value; 2],
            input.viewport,
            rule,
        );
        assert!(
            [legacy.x, legacy.y, legacy.width, legacy.height]
                .into_iter()
                .all(f32::is_finite)
        );
    }
}

#[test]
fn subnormal_arrow_extent_retains_ordered_padding_bounds() {
    let quantum = f32::from_bits(1);
    let input = point_input([0.0, 0.0], VIEWPORT, [3.0 * quantum, 1.0]);
    let placed = place(input, &pipeline(&[Arrow { padding: 1.0 }]));
    assert_finite(placed);
    assert_eq!(placed.arrow.unwrap().offset, 2.0 * quantum);
}

#[test]
fn subnormal_legacy_viewport_retains_a_nonnegative_inset_span() {
    let quantum = f32::from_bits(1);
    let (placed, side) = compute_placement(
        Rect::new(0.0, 0.0, 0.0, 0.0),
        [1.0, 1.0],
        Rect::new(0.0, 0.0, 2.0, 3.0 * quantum),
        Placement {
            margin: 1.0,
            adjustments: Adjust::empty(),
            ..Placement::default()
        },
    );
    assert_eq!(side, Below);
    assert_eq!(placed, Rect::new(0.0, 0.0, 1.0, 1.0));
}

#[test]
fn resolving_finishing_and_exact_projective_clamp_are_heap_free() {
    let input = projective_input();
    let spec = AnchorPlacementSpec {
        target: NodeId::default(),
        placement: A::BottomStart,
        offset: [0.0; 2],
        flip: false,
        clamp_to_viewport: true,
    };
    let stages = PlacementPipeline::from_anchor_spec(spec);
    assert!(place(input, &stages).local_bounds().x < 70.0);
    let generic = [shift(true, true), Arrow { padding: 2.0 }, Hide];
    let thin = thin_fit_input();
    let allocations = measure(|| {
        for _ in 0..128 {
            let stages = black_box(PlacementPipeline::from_anchor_spec(black_box(spec)));
            let plan = black_box(FloatingEngine::resolve(black_box(input), &stages));
            black_box(FloatingEngine::finish(&plan, black_box([20.0, 12.0])));
            let point = GeometryInput {
                local_to_collision: None,
                ..input
            };
            let normal = pipeline(black_box(&generic));
            black_box(place(black_box(point), &normal));
            black_box(place(black_box(thin), &normal));
        }
    });
    assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
}
