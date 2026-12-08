use fret_render::{Color, DrawCmd, DrawList, MaterialId, StrokeLineCap};

use super::super::sample_cubic_at_t;
use super::SdfCurveInstance;

#[test]
fn analytic_cubic_matches_dense_centerline_reference_including_cusps_and_loops() {
    for points in [
        [[0.0, 0.0], [40.0, 0.0], [60.0, 80.0], [120.0, 80.0]],
        [[14.0, 25.0], [90.0, -90.0], [-90.0, -90.0], [14.0, 25.0]],
        [[20.0, 40.0], [100.0, 40.0], [-20.0, 40.0], [20.0, 40.0]],
        [[1.0, 1.0]; 4],
    ] {
        let stroke =
            SdfCurveInstance::new(points, 6.0, StrokeLineCap::Round, Color::WHITE).unwrap();
        let samples = (0..=4096)
            .map(|step| sample_cubic_at_t(points, step as f32 / 4096.0).point)
            .collect::<Vec<_>>();
        for query in [
            [0.0, 0.0],
            [20.0, 40.0],
            [62.0, 44.0],
            [60.0, 85.0],
            [1.0, -10.0],
        ] {
            let dense = samples
                .iter()
                .map(|point| (point[0] - query[0]).hypot(point[1] - query[1]))
                .fold(f32::INFINITY, f32::min)
                - 3.0;
            let actual = stroke.signed_distance(query, 2.0);
            assert!(
                (actual - dense).abs() <= 0.03,
                "{points:?} at {query:?}: {actual} vs {dense}"
            );
            assert_eq!(
                stroke.hit_test(query, 2.0, 0.0),
                stroke.coverage(query, 2.0) >= 0.5
            );
        }
    }
}

#[test]
fn material_encoding_and_aa_distinguish_round_square_and_butt_caps() {
    let points = [[0.0, 0.0], [4.0, 0.0], [8.0, 0.0], [12.0, 0.0]];
    let [round, butt, square] = [
        StrokeLineCap::Round,
        StrokeLineCap::Butt,
        StrokeLineCap::Square,
    ]
    .map(|cap| {
        SdfCurveInstance::new(points, 4.0, cap, Color::from_linear(25.0, 0.5, 0.0, 1.0)).unwrap()
    });
    assert_eq!(size_of::<SdfCurveInstance>(), 48);
    assert_eq!(butt.coverage([-0.25, 0.0], 1.0), 0.25);
    assert_eq!(butt.coverage([0.25, 0.0], 1.0), 0.75);
    assert_eq!(square.coverage([-2.25, 0.0], 1.0), 0.25);
    assert!(!round.hit_test([-1.75, -1.75], 1.0, 0.0));
    assert!(square.hit_test([-1.75, -1.75], 1.0, 0.0));
    let mut list = DrawList::new();
    assert!(round.emit(&mut list, MaterialId(23), 2.0));
    let [
        DrawCmd::CustomMaterial {
            payload,
            vertex_count: 4,
            ..
        },
    ] = list.commands()
    else {
        panic!("expected a single material instance");
    };
    let bytes = list.material_payload(*payload).unwrap();
    assert_eq!(bytes.len(), 48);
    assert_eq!(bytes[32..36], 2.0_f32.to_le_bytes());
    assert_eq!(
        bytes[40..48],
        [0x40, 0x4e, 0x00, 0x38, 0x00, 0x00, 0x00, 0x3c]
    );
}

#[test]
fn miter_limit_bevels_the_outer_corner_and_keeps_one_pixel_aa() {
    let join = |limit| {
        SdfCurveInstance::miter_join(
            [-8.0, 0.0],
            [0.0, 0.0],
            [0.0, 8.0],
            4.0,
            limit,
            Color::WHITE,
        )
        .unwrap()
    };
    let miter = join(2.0);
    let bevel = join(1.0);
    assert!(miter.hit_test([1.75, -1.75], 1.0, 0.0));
    assert!(!bevel.hit_test([1.75, -1.75], 1.0, 0.0));
    assert_eq!(miter.coverage([2.25, -1.0], 1.0), 0.25);
    assert_eq!(miter.coverage([1.75, -1.0], 1.0), 0.75);
    assert_eq!(bevel.coverage([1.0, -1.0], 1.0), 0.5);
}
