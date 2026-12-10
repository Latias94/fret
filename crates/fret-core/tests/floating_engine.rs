#![forbid(unsafe_code)]

use std::hint::black_box;

use allocation_counter::measure;
use fret_core::{
    NodeId,
    behaviors::{
        AnchorPlacement, AnchorPlacementSpec, FallbackStrategy, FitStatus, FloatingEngine,
        GeometryInput, PlacedLayer, Placement, PlacementAdjustments, PlacementAlign,
        PlacementConfigError, PlacementPipeline, PlacementSide, PlacementSize, PlacementStatus,
        PlacementStep, PlacementTarget, PlacementVisibility, compute_placement,
    },
    layout::ArrowLayout,
};
use fret_render::{Affine2d, Homography2d, Rect};

use AnchorPlacement as A;
use PlacementAdjustments as Adjust;
use PlacementSide::{Above, Below, Left, Right};
use PlacementStep::{Arrow, Flip, Hide, Offset, Shift, Size};

const VIEWPORT: Rect = Rect::new(0.0, 0.0, 200.0, 160.0);
const COUNTEREXAMPLE: Homography2d =
    Homography2d([[0.0, 1.0, -0.005], [-1.0, 0.0, 0.0], [100.0, 0.0, 1.0]]);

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

fn place(input: GeometryInput, pipeline: &PlacementPipeline) -> PlacedLayer {
    FloatingEngine::finish(
        &FloatingEngine::resolve(input, pipeline),
        input.natural_local,
    )
    .placed()
    .unwrap()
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

fn projective_input() -> GeometryInput {
    let mut input = virtual_input(Rect::new(36.0, 120.0, 0.0, 0.0), VIEWPORT, [20.0, 12.0]);
    input.local_to_collision = Some(COUNTEREXAMPLE);
    input
}

#[test]
fn exact_projective_clamp_finds_the_nearest_local_origin_on_the_feasible_edge() {
    let input = projective_input();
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
        }
    });
    assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
}
