use std::f32::consts::FRAC_PI_2;

use fret_canvas::{
    CanvasCmd, Painter2D, PathBuilder, SelectionLasso, SelectionMatch, SelectionRect, ViewPanner,
    arrowhead_polygon, cubic_wire, flatten_cubic, hit_test_cubic, hit_test_path, hit_test_polyline,
    offset_bidirectional_cubic, offset_bidirectional_line, sample_cubic_at_arc_fraction,
    sample_cubic_at_t, self_loop_cubic, smooth_step_path,
};
use fret_render::{Color, DrawList, Rect};

fn distance(left: [f32; 2], right: [f32; 2]) -> f32 {
    (left[0] - right[0]).hypot(left[1] - right[1])
}

fn cubic_point(cubic: [[f32; 2]; 4], parameter: f64) -> [f32; 2] {
    let rest = 1.0 - parameter;
    let weights = [
        rest.powi(3),
        3.0 * rest.powi(2) * parameter,
        3.0 * rest * parameter.powi(2),
        parameter.powi(3),
    ];
    std::array::from_fn(|axis| {
        cubic
            .iter()
            .zip(weights)
            .map(|(point, weight)| f64::from(point[axis]) * weight)
            .sum::<f64>() as f32
    })
}

#[test]
fn builder_shares_chords_with_the_stock_painter_and_measures_across_moves() {
    let mut builder = PathBuilder::new();
    builder
        .move_to([0.0, 0.0])
        .line_to([3.0, 0.0])
        .line_to([3.0, 4.0])
        .close()
        .move_to([20.0, 0.0])
        .quad_to([25.0, 10.0], [30.0, 0.0])
        .arc([40.0, 0.0], 10.0, std::f32::consts::PI, -FRAC_PI_2);
    let path = builder.as_path();
    let mut edges = Vec::new();
    path.flatten(0.05, |edge| edges.push(edge));
    assert_eq!(edges[2].points, [[3.0, 4.0], [0.0, 0.0]]);
    assert_eq!(edges[2].arc_length, [7.0, 12.0]);
    assert_eq!(edges[3].points[0], [20.0, 0.0]);
    assert_eq!(edges[3].arc_length[0], 12.0);
    assert_eq!(edges[3].subpath_index, 1);
    assert_eq!(edges[3].segment_index, 0);
    assert!(edges.windows(2).all(|pair| {
        pair[0].arc_length[1] == pair[1].arc_length[0] && pair[0].t[1] > pair[0].t[0]
    }));
    assert!(distance(edges.last().unwrap().points[1], [40.0, 10.0]) < 1e-5);

    let hit = hit_test_path(path, [25.0, 5.1], 0.25, 0.2).unwrap();
    assert_eq!((hit.subpath_index, hit.segment_index), (1, 0));
    assert!((hit.t - 0.5).abs() < 1e-4);
    assert!((hit.distance - 0.1).abs() < 1e-5);
    assert!(hit.arc_length > 12.0);
    assert!(hit_test_path(path, [12.0, 0.0], 0.25, 0.1).is_none());

    let mut painter = Painter2D::new();
    painter.push(CanvasCmd::Path {
        path: builder.build(),
        stroke_width: 2.0,
        color: Color::WHITE,
    });
    let mut draw = DrawList::new();
    painter.emit_draw_list(&mut draw, 0.05);
    assert!(draw.is_balanced());
    assert_eq!(draw.icons().len(), 2);

    let controls = [[0.0, 0.0], [0.0, 80.0], [100.0, 80.0], [100.0, 0.0]];
    let mut builder = PathBuilder::new();
    builder
        .move_to(controls[0])
        .cubic_to(controls[1], controls[2], controls[3]);
    let mut points = vec![controls[0]];
    builder
        .as_path()
        .flatten(0.05, |edge| points.push(edge.points[1]));
    assert_eq!(points, flatten_cubic(controls, 0.05));
    builder.clear();
    assert!(builder.as_path().bounds().is_none());
}

#[test]
fn polyline_pick_includes_closure_degenerate_points_and_sharp_bends() {
    let points = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
    let hit = hit_test_polyline(&points, false, [9.0, 3.0], 1.0).unwrap();
    assert_eq!(hit.point, [10.0, 3.0]);
    assert_eq!(hit.segment_index, 1);
    assert_eq!(hit.distance, 1.0);
    assert_eq!(hit.arc_length, 13.0);
    assert!((hit.t - 0.3).abs() < 1e-6);
    assert!(hit_test_polyline(&points, false, [4.0, 4.0], 0.1).is_none());
    let closing = hit_test_polyline(&points, true, [4.0, 4.0], 0.0).unwrap();
    assert_eq!(closing.segment_index, 2);
    assert_eq!(closing.point, [4.0, 4.0]);
    assert!(hit_test_polyline(&[[1.0, 2.0]], false, [1.0, 2.0], 0.0).is_some());
    assert!(hit_test_polyline(&points, true, [f32::NAN, 0.0], 1.0).is_none());
    assert!(hit_test_polyline(&points, true, [0.0; 2], -1.0).is_none());
}

#[test]
fn zero_radius_picks_exact_lines_and_collinear_cubics() {
    let cubic = [[-5.0, -5.0], [-4.0, -4.0], [-3.0, -3.0], [-2.0, -2.0]];
    let line = [cubic[0], cubic[3]];
    let query = cubic[1];
    let mut path = PathBuilder::new();
    path.move_to(line[0]).cubic_to(cubic[1], cubic[2], line[1]);
    for hit in [
        hit_test_polyline(&line, false, query, 0.0),
        hit_test_cubic(cubic, query, 0.05, 0.0),
        hit_test_path(path.as_path(), query, 0.05, 0.0),
    ] {
        let hit = hit.unwrap();
        assert_eq!((hit.point, hit.distance), (query, 0.0));
        assert!((hit.t - 1.0 / 3.0).abs() < 1e-6);
    }
    let off_line = [query[0].next_up(), query[1]];
    assert!(hit_test_polyline(&line, false, off_line, 0.0).is_none());
    assert!(hit_test_cubic(cubic, off_line, 0.05, 0.0).is_none());
}

#[test]
fn refined_cubic_pick_agrees_with_dense_sampling_at_cusps_and_crossings() {
    let curves = [
        (
            [[0.0, 0.0], [0.0, 0.0], [0.0, 0.0], [100.0, 0.0]],
            [13.0, 0.2],
        ),
        (
            [[0.0, 0.0], [80.0, 0.0], [80.0, 0.0], [0.0, 0.0]],
            [60.25, 0.0],
        ),
        (
            [[0.0, 0.0], [130.0, 140.0], [-130.0, 140.0], [20.0, 0.0]],
            [12.0, 12.0],
        ),
        (
            [[10.0, 10.0], [14.0, 95.0], [75.0, -44.0], [100.0, 12.0]],
            [54.0, 16.0],
        ),
    ];
    for (cubic, query) in curves {
        let dense = (0..=50_000)
            .map(|step| distance(cubic_point(cubic, f64::from(step) / 50_000.0), query))
            .fold(f32::INFINITY, f32::min);
        let hit = hit_test_cubic(cubic, query, 3.0, dense + 0.002).unwrap();
        assert!(
            (hit.distance - dense).abs() < 0.002,
            "{hit:?}, dense {dense}"
        );
        assert!(distance(hit.point, cubic_point(cubic, f64::from(hit.t))) < 1e-4);
        assert!(hit_test_cubic(cubic, query, 3.0, (dense - 0.002).max(0.0)).is_none());
    }
    assert!(hit_test_cubic([[f32::NAN; 2]; 4], [0.0; 2], 0.1, 1.0).is_none());
    assert!(hit_test_cubic([[10.0; 2]; 4], [10.0; 2], 0.1, 0.0).is_some());
    let flat = [[0.0; 2], [0.0; 2], [0.0; 2], [100.0, 0.0]];
    let hit = hit_test_cubic(flat, [50.0, 0.0], 0.1, 0.0).unwrap();
    assert_eq!((hit.point, hit.arc_length), ([50.0, 0.0], 50.0));
}

#[test]
fn graph_edges_supply_length_anchors_tangents_and_distinct_transition_lanes() {
    let asymmetric = [[0.0; 2], [0.0; 2], [0.0; 2], [100.0, 0.0]];
    let parametric = sample_cubic_at_t(asymmetric, 0.5);
    let measured = sample_cubic_at_arc_fraction(asymmetric, 0.5, 0.05);
    assert_eq!(parametric.point, [12.5, 0.0]);
    assert!((parametric.arc_length - 12.5).abs() < 1e-5);
    assert!(distance(measured.point, [50.0, 0.0]) < 1e-4);
    assert_eq!(measured.arc_length, 50.0);
    assert_eq!(measured.tangent, [1.0, 0.0]);
    assert_eq!(measured.normal, [0.0, 1.0]);
    assert_eq!(sample_cubic_at_t(asymmetric, 0.0).tangent, [1.0, 0.0]);

    let wire = cubic_wire([4.0, 5.0], [100.0, 70.0], [5.0, 0.0], [0.0, -2.0], 0.5);
    assert!(wire[1][0] > 4.0 && wire[1][1] == 5.0);
    assert!(wire[2][0] == 100.0 && wire[2][1] < 70.0);
    let curved_mid = sample_cubic_at_arc_fraction(wire, 0.5, 0.01);
    let dense_lengths = |start: f64, end: f64| {
        (1..=4000)
            .map(|step| {
                let at = |step| cubic_point(wire, start + (end - start) * f64::from(step) / 4000.0);
                distance(at(step - 1), at(step))
            })
            .sum::<f32>()
    };
    let midway = f64::from(curved_mid.t);
    assert!((dense_lengths(0.0, midway) - dense_lengths(midway, 1.0)).abs() < 0.02);
    let arrow = arrowhead_polygon(measured.point, measured.tangent, 8.0, 6.0).unwrap();
    assert_eq!(arrow, [[50.0, 0.0], [42.0, 3.0], [42.0, -3.0]]);
    assert!(arrowhead_polygon([0.0; 2], [0.0; 2], 8.0, 6.0).is_none());

    let [forward, reverse] = offset_bidirectional_line([0.0, 0.0], [10.0, 0.0], 2.0);
    assert_eq!(forward, [[0.0, 2.0], [10.0, 2.0]]);
    assert_eq!(reverse, [[10.0, -2.0], [0.0, -2.0]]);
    let [forward, reverse] = offset_bidirectional_cubic(wire, 4.0);
    let query = sample_cubic_at_t(forward, 0.5).point;
    assert!(hit_test_cubic(forward, query, 0.2, 0.01).is_some());
    assert!(hit_test_cubic(reverse, query, 0.2, 1.0).is_none());

    let loop_curve = self_loop_cubic([5.0, 12.0], [0.0, -1.0], 30.0);
    assert_eq!(loop_curve[0], loop_curve[3]);
    let apex = sample_cubic_at_arc_fraction(loop_curve, 0.5, 0.05);
    assert!(distance(apex.point, [5.0, -18.0]) < 1e-4);
    assert!(apex.tangent[0].abs() > 0.99);
    assert!(hit_test_cubic(loop_curve, apex.point, 0.2, 0.01).is_some());
}

#[test]
fn orthogonal_wires_round_corners_without_changing_port_tangents() {
    for (start_dir, end_dir, end) in [
        ([1.0, 0.0], [-1.0, 0.0], [100.0, 40.0]),
        ([1.0, 0.0], [1.0, 0.0], [100.0, 40.0]),
        ([1.0, 0.0], [-1.0, 0.0], [-100.0, 0.0]),
        ([0.0, -1.0], [1.0, 0.0], [100.0, 40.0]),
    ] {
        let path = smooth_step_path([0.0; 2], end, start_dir, end_dir, 8.0, 15.0);
        let mut edges = Vec::new();
        path.flatten(0.05, |edge| edges.push(edge));
        let [start, next] = edges.first().unwrap().points;
        let [previous, finish] = edges.last().unwrap().points;
        assert_eq!(start, [0.0; 2]);
        assert_eq!(finish, end);
        for axis in 0..2 {
            assert_eq!(
                next[axis] - start[axis],
                start_dir[axis] * distance(next, start)
            );
            assert_eq!(
                previous[axis] - finish[axis],
                end_dir[axis] * distance(previous, finish)
            );
        }
        assert!(edges.iter().any(|edge| {
            edge.points[0][0] != edge.points[1][0] && edge.points[0][1] != edge.points[1][1]
        }));
    }
}

#[test]
fn selection_checks_crossing_segments_and_concave_marquee_notches() {
    let contains =
        SelectionRect::from_corners([10.0, 10.0], [0.0, 0.0], SelectionMatch::Contains).unwrap();
    let intersects =
        SelectionRect::new(Rect::new(0.0, 0.0, 10.0, 10.0), SelectionMatch::Intersects).unwrap();
    let partial = Rect::new(8.0, 8.0, 10.0, 10.0);
    assert!(!contains.matches_rect(partial));
    assert!(intersects.matches_rect(partial));
    assert!(contains.matches_rect(Rect::new(1.0, 1.0, 9.0, 9.0)));
    assert!(contains.intersects_polyline(&[[-5.0, 2.0], [15.0, 2.0]], false));
    assert!(!intersects.intersects_polyline(&[[-5.0, 12.0], [15.0, 12.0]], false));
    let closing = [[-5.0, 5.0], [-5.0, 15.0], [15.0, 15.0], [15.0, 5.0]];
    assert!(!intersects.intersects_polyline(&closing, false));
    assert!(intersects.intersects_polyline(&closing, true));

    let outline = [
        [0.0, 0.0],
        [10.0, 0.0],
        [10.0, 10.0],
        [6.0, 10.0],
        [6.0, 4.0],
        [4.0, 4.0],
        [4.0, 10.0],
        [0.0, 10.0],
    ];
    let lasso = SelectionLasso::new(outline, SelectionMatch::Contains).unwrap();
    assert!(lasso.contains_point([4.0, 7.0]));
    assert!(!lasso.contains_point([5.0, 7.0]));
    assert!(!lasso.matches_rect(Rect::new(2.0, 5.0, 6.0, 2.0)));
    assert!(!lasso.matches_rect(Rect::new(2.0, 5.0, 6.0, 0.0)));
    assert!(lasso.matches_rect(Rect::new(0.0, 0.0, 10.0, 4.0)));
    let lasso = SelectionLasso::new(outline, SelectionMatch::Intersects).unwrap();
    assert!(lasso.matches_rect(Rect::new(-2.0, -2.0, 14.0, 14.0)));
    assert!(!lasso.matches_rect(Rect::new(4.5, 5.0, 1.0, 3.0)));
    assert!(lasso.intersects_polyline(&[[-5.0, 2.0], [15.0, 2.0]], false));
    let wire = [[-5.0, 12.0], [-5.0, 0.0], [15.0, 0.0], [15.0, 12.0]];
    assert!(lasso.intersects_cubic(wire, 0.05));
    assert!(intersects.intersects_cubic(wire, 0.05));
    assert!(!lasso.intersects_cubic(wire.map(|point| [point[0], point[1] + 20.0]), 0.05));
}

#[test]
fn lasso_contains_marquees_across_retraced_edges() {
    let outline = [
        [0.0, 0.0],
        [10.0, 0.0],
        [10.0, 10.0],
        [5.0, 10.0],
        [5.0, 2.0],
        [5.0, 6.0],
        [5.0, 10.0],
        [0.0, 10.0],
    ];
    let lasso = SelectionLasso::new(outline, SelectionMatch::Contains).unwrap();
    assert!(lasso.matches_rect(Rect::new(3.0, 3.0, 4.0, 4.0)));
    assert!(lasso.matches_rect(Rect::new(3.0, 4.0, 4.0, 4.0)));
    assert!(!lasso.matches_rect(Rect::new(3.0, 3.0, 4.0, 8.0)));
    let retraced = SelectionLasso::new(
        [
            [0.0, 0.0],
            [4.0, 0.0],
            [4.0, 4.0],
            [0.0, 4.0],
            [4.0, 4.0],
            [4.0, 0.0],
        ],
        SelectionMatch::Contains,
    )
    .unwrap();
    assert!(!retraced.matches_rect(Rect::new(0.0, 0.0, 4.0, 4.0)));
}

#[test]
fn visible_data_rect_and_minimap_share_a_pan_independent_projection() {
    let mut view = ViewPanner::new(Rect::new(30.0, 80.0, 400.0, 200.0), 0.1, 8.0).unwrap();
    assert!(view.set_view([15.0, -30.0], 2.0));
    let visible = view.visible_data_rect();
    assert_eq!(visible, Rect::new(-85.0, -80.0, 200.0, 100.0));
    assert_eq!(view.screen_to_data([30.0, 80.0]), [-85.0, -80.0]);
    assert_eq!(view.screen_to_data([430.0, 280.0]), [115.0, 20.0]);
    let content = Rect::new(-100.0, -50.0, 400.0, 200.0);
    let minimap = Rect::new(12.0, 24.0, 100.0, 100.0);
    let point = [-100.0, -50.0];
    let mapped = ViewPanner::data_to_minimap(point, content, minimap).unwrap();
    assert_eq!(mapped, [12.0, 49.0]);
    assert_eq!(
        ViewPanner::minimap_to_data(mapped, content, minimap),
        Some(point)
    );
    assert_eq!(
        ViewPanner::minimap_to_data([62.0, 74.0], content, minimap),
        Some([100.0, 50.0])
    );
    assert!(ViewPanner::data_to_minimap(point, content, Rect::default()).is_none());

    let far = f64::from(1e12_f32);
    assert!(view.set_view([far, far], 8.0));
    let distant = view.visible_data_rect();
    assert!(f64::from(distant.x) <= far - 25.0);
    assert!(f64::from(distant.x + distant.width) >= far + 25.0);
}

#[test]
fn visible_rect_rounds_the_finite_axis_even_when_the_other_overflows() {
    let mut view = ViewPanner::new(Rect::new(0.0, 0.0, 400.0, 200.0), 1e-38, 8.0).unwrap();
    assert!(view.set_view([4e38, 1e39], 1e-35));
    let visible = view.visible_data_rect();
    assert!(visible.width.is_infinite() && !(visible.x + visible.width).is_nan());

    for transpose in [false, true] {
        let axes = |[horizontal, vertical]: [f64; 2]| {
            if transpose {
                [vertical, horizontal]
            } else {
                [horizontal, vertical]
            }
        };
        let [width, height] = axes([400.0, 200.0]);
        let mut view =
            ViewPanner::new(Rect::new(0.0, 0.0, width as f32, height as f32), 1e-38, 8.0).unwrap();
        assert!(view.set_view(axes([4e38, 2.23e36]), 1e-35));
        let visible = view.visible_data_rect();
        let [_, min] = axes([f64::from(visible.x), f64::from(visible.y)]);
        let [_, max] = axes([
            f64::from(visible.x + visible.width),
            f64::from(visible.y + visible.height),
        ]);
        let [_, expected_min] = axes(view.screen_to_data([0.0, 0.0]));
        let [_, expected_max] = axes(view.screen_to_data([width, height]));
        assert!(
            min.is_finite() && min <= expected_min,
            "{min} > {expected_min}"
        );
        assert!(
            max.is_finite() && max >= expected_max,
            "{max} < {expected_max}"
        );
    }
}
