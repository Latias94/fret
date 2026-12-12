use fret_canvas::{
    GradientInterpolation, GradientRamp, PathBuilder, StrokeDash, StrokeMesh, StrokeOptions,
    StrokePaint,
};
use fret_render::{Color, DrawCmd, DrawList, MaterialId, Rect, StrokeLineCap, StrokeLineJoin};

fn path(points: &[[f32; 2]], closed: bool) -> PathBuilder {
    let mut builder = PathBuilder::new();
    if let Some((start, rest)) = points.split_first() {
        builder.move_to(*start);
        for point in rest {
            builder.line_to(*point);
        }
        if closed {
            builder.close();
        }
    }
    builder
}

fn mesh(points: &[[f32; 2]], options: StrokeOptions<'_>) -> StrokeMesh {
    let mut mesh = StrokeMesh::new();
    assert!(mesh.append_path(path(points, false).as_path(), options, 1.0, 0.05, None));
    assert_valid_mesh(&mesh);
    mesh
}

#[test]
fn cubic_and_explicit_chords_have_identical_indexed_stroke_geometry() {
    let [start, first, second, end] = [[4.0, 12.0], [22.0, 2.0], [42.0, 34.0], [76.0, 19.0]];
    let mut builder = PathBuilder::new();
    builder.move_to(start).cubic_to(first, second, end);
    let chords = fret_canvas::flatten_cubic([start, first, second, end], 0.25);
    let explicit = path(&chords, false).build();
    let options = StrokeOptions {
        width: 2.0,
        ..StrokeOptions::default()
    };
    let mut expected = StrokeMesh::new();
    assert!(expected.append_path(&explicit, options, 1.0, 0.25, None));
    let mut actual = StrokeMesh::new();
    for _ in 0..4 {
        actual.clear();
        assert!(actual.append_path(builder.as_path(), options, 1.0, 0.25, None));
        assert_eq!(actual.vertices, expected.vertices);
        assert_eq!(actual.indices, expected.indices);
        assert_eq!(actual.bounds, expected.bounds);
    }
}

fn assert_valid_mesh(mesh: &StrokeMesh) {
    let bounds = mesh.bounds.unwrap();
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
    assert!(mesh.vertices.iter().all(|vertex| {
        vertex
            .position
            .into_iter()
            .chain(vertex.color)
            .all(f32::is_finite)
            && bounds.contains(vertex.position[0], vertex.position[1])
    }));
    assert_eq!(mesh.indices.len() % 3, 0);
    for triangle in mesh.indices.as_chunks::<3>().0 {
        let [origin, left, right] = triangle.map(|index| mesh.vertices[index as usize].position);
        let [left_x, left_y] = [left[0] - origin[0], left[1] - origin[1]];
        let [right_x, right_y] = [right[0] - origin[0], right[1] - origin[1]];
        assert!(left_x * right_y - left_y * right_x > 0.0);
    }
}

fn sample(mesh: &StrokeMesh, point: [f32; 2]) -> Option<[f32; 4]> {
    let side = |from: [f32; 2], to: [f32; 2]| {
        (to[0] - from[0]) * (point[1] - from[1]) - (to[1] - from[1]) * (point[0] - from[0])
    };
    mesh.indices.as_chunks::<3>().0.iter().find_map(|triangle| {
        let vertices = triangle.map(|index| mesh.vertices[index as usize]);
        let [first, second, third] = vertices.map(|vertex| vertex.position);
        let weights = [side(second, third), side(third, first), side(first, second)];
        weights.into_iter().all(|weight| weight >= 0.0).then(|| {
            std::array::from_fn(|channel| {
                vertices
                    .iter()
                    .zip(weights)
                    .map(|(vertex, weight)| vertex.color[channel] * weight)
                    .sum::<f32>()
                    / weights.iter().sum::<f32>()
            })
        })
    })
}

#[test]
fn wide_strokes_keep_inner_coverage_at_a_short_corner() {
    for line_join in [
        StrokeLineJoin::Miter,
        StrokeLineJoin::Bevel,
        StrokeLineJoin::Round,
    ] {
        for direction in [-1.0, 1.0] {
            let mesh = mesh(
                &[[0.0, 0.0], [1.0, 0.0], [1.0, 20.0 * direction]],
                StrokeOptions {
                    width: 20.0,
                    line_join,
                    ..Default::default()
                },
            );
            for point in [[-5.0, 2.0], [-8.0, 4.0], [-8.0, 12.0], [0.5, 2.0]] {
                let [x, y] = point;
                assert!(sample(&mesh, [x, y * direction]).is_some_and(|color| color[3] > 0.99));
            }
        }
    }
}

#[test]
fn offscreen_dashes_preserve_phase_and_budget_across_edges_and_moves() {
    let options = StrokeOptions {
        width: 4.0,
        line_join: StrokeLineJoin::Bevel,
        dash: Some(StrokeDash {
            dash_len: 1.0,
            gap_len: 1.0,
            phase: 0.25,
        }),
        ..Default::default()
    };
    let long = path(&[[0.0, 0.0], [50_000.0, 0.0]], false);
    let mut split = path(&[[0.0, -5.0], [9_999.0, -5.0]], false);
    split
        .move_to([9_999.0, 0.0])
        .line_to([19_999.5, 0.0])
        .line_to([50_000.0, 0.0]);
    for builder in [long, split] {
        let mut clipped = StrokeMesh::new();
        assert!(clipped.append_path(
            builder.as_path(),
            options,
            4.0,
            0.05,
            Some(Rect::new(20_000.0, -3.0, 10.0, 6.0))
        ));
        assert_valid_mesh(&clipped);
        assert!(clipped.vertices.len() < 200);
        assert!(!clipped.dash_truncated());
        for dash in 0..5 {
            let start = 20_000.0 + dash as f32 * 2.0;
            assert!(sample(&clipped, [start + 0.25, 0.0]).is_some_and(|color| color[3] == 1.0));
            assert!(sample(&clipped, [start + 1.25, 0.0]).is_none());
            assert!(clipped.vertices.iter().any(|vertex| {
                vertex.position == [start + 0.625, 1.875] && vertex.color[3] == 1.0
            }));
        }
    }
}

#[test]
fn dense_visible_dashes_report_truncation_and_keep_a_repeatable_prefix() {
    let path = path(&[[0.0, 0.0], [50_000.0, 0.0]], false);
    let options = StrokeOptions {
        width: 4.0,
        line_join: StrokeLineJoin::Bevel,
        dash: Some(StrokeDash {
            dash_len: 1.0,
            gap_len: 1.0,
            phase: 0.0,
        }),
        ..Default::default()
    };
    let viewport = Some(Rect::new(20_000.0, -3.0, 15_000.0, 6.0));
    let mut mesh = StrokeMesh::new();
    let mut expected = None;
    for _ in 0..2 {
        assert!(!mesh.dash_truncated());
        assert!(mesh.append_path(path.as_path(), options, 4.0, 0.05, viewport));
        assert!(mesh.dash_truncated());
        let bounds = mesh.bounds.unwrap();
        assert!(bounds.x < 20_001.0 && bounds.x + bounds.width < 30_000.0);
        assert!(sample(&mesh, [20_000.5, 0.0]).is_some_and(|color| color[3] == 1.0));
        let actual = (mesh.vertices.clone(), mesh.indices.clone());
        assert_eq!(*expected.get_or_insert_with(|| actual.clone()), actual);
        mesh.clear();
    }
}

#[test]
fn square_cap_extension_keeps_endpoint_colors_and_centerline_stops() {
    let mut ramp = GradientRamp::new(Color::BLACK, Color::BLACK).unwrap();
    let stop = ramp.add_stop(0.25).unwrap();
    assert!(ramp.set_color(stop, Color::WHITE));
    let mesh = mesh(
        &[[0.0, 0.0], [100.0, 0.0]],
        StrokeOptions {
            width: 20.0,
            line_cap: StrokeLineCap::Square,
            paint: StrokePaint::Ramp(&ramp),
            ..Default::default()
        },
    );
    assert_eq!(sample(&mesh, [25.0, 0.0]), Some([1.0; 4]));
    for point in [[-5.0, 0.0], [105.0, 0.0]] {
        assert_eq!(sample(&mesh, point), Some(Color::BLACK.to_array()));
    }
}

#[test]
fn overlapping_butt_feathers_fade_with_run_length() {
    for length in [0.5, 0.1, 0.01] {
        let mesh = mesh(
            &[[0.0, 0.0], [length, 0.0]],
            StrokeOptions {
                width: 4.0,
                paint: StrokePaint::Solid(Color::from_linear(0.5, 0.0, 0.0, 0.8)),
                ..Default::default()
            },
        );
        let [red, _, _, alpha] = sample(&mesh, [length * 0.5, 0.0]).unwrap();
        assert!((alpha - 0.8 * length).abs() < 1e-6);
        assert!((red - alpha * 0.5).abs() < 1e-6);
    }
}

#[test]
fn oklab_tessellates_even_between_close_ramp_stops() {
    let red = Color::from_linear(1.0, 0.0, 0.0, 1.0);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
    let mut ramp = GradientRamp::new(red, blue).unwrap();
    let left = ramp.add_stop(0.501).unwrap();
    let right = ramp.add_stop(0.505).unwrap();
    assert!(ramp.set_color(left, red) && ramp.set_color(right, blue));
    ramp.set_interpolation(GradientInterpolation::Oklab);
    let mesh = mesh(
        &[[0.0, 0.0], [1000.0, 0.0]],
        StrokeOptions {
            width: 4.0,
            line_cap: StrokeLineCap::Round,
            paint: StrokePaint::Ramp(&ramp),
            ..Default::default()
        },
    );
    for (x, amount) in [(502.0, 0.502), (503.0, 0.503), (504.0, 0.504)] {
        let actual = sample(&mesh, [x, 0.0]).unwrap();
        let expected = ramp.sample(amount).to_array();
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(actual, expected)| (actual - expected).abs() < 1e-4)
        );
    }
}

#[test]
fn feather_uses_the_actual_positive_scale() {
    let path = path(&[[0.0, 0.0], [100.0, 0.0]], false);
    let mut mesh = StrokeMesh::new();
    for scale in [0.0, -1.0, f32::INFINITY, f32::NAN, f32::from_bits(1)] {
        assert!(!mesh.append_path(path.as_path(), StrokeOptions::default(), scale, 0.05, None));
        assert!(mesh.vertices.is_empty());
    }
    let scale = 0.004;
    assert!(mesh.append_path(path.as_path(), StrokeOptions::default(), scale, 0.05, None));
    assert!((mesh.bounds.unwrap().height - 2.0 / scale).abs() < 0.001);
    assert!((sample(&mesh, [50.0, 0.0]).unwrap()[3] - 0.0016).abs() < 1e-7);
}

#[test]
fn unrepresentable_control_bounds_can_enclose_representable_stroke_vertices() {
    let mut path = PathBuilder::new();
    path.move_to([0.0, 0.0])
        .cubic_to([-2e38, 0.0], [2e38, 0.0], [0.0, 0.0]);
    assert!(path.as_path().bounds().is_none());
    let viewport = Some(Rect::new(-10.0, -5.0, 20.0, 10.0));
    let mut mesh = StrokeMesh::new();
    assert!(mesh.append_path(
        path.as_path(),
        StrokeOptions::default(),
        1.0,
        0.05,
        viewport
    ));
    let bounds = mesh.bounds.unwrap();
    assert!(bounds.width.is_finite() && bounds.contains(-5e37, 0.0) && bounds.contains(5e37, 0.0));
}

#[test]
fn repeated_appends_preserve_the_exact_union_before_rounding() {
    let path = path(&[[-0.1, 0.0], [1.5, 0.0]], false);
    let mut mesh = StrokeMesh::new();
    let options = StrokeOptions::default();
    assert!(mesh.append_path(path.as_path(), options, 1.0, 0.05, None));
    let first = mesh.bounds;
    for _ in 0..32 {
        assert!(mesh.append_path(path.as_path(), options, 1.0, 0.05, None));
        assert_eq!(mesh.bounds, first);
    }
    assert_eq!(mesh.finish_batch().map(|batch| batch.bounds), first);
}

#[test]
fn solid_and_thin_strokes_have_premultiplied_core_and_transparent_pixel_fringe() {
    let points = [[0.0, 0.0], [10.0, 0.0]];
    let tint = Color::from_linear(0.5, 1.0, 0.25, 0.8);
    let options = StrokeOptions {
        width: 4.0,
        paint: StrokePaint::Solid(tint),
        ..Default::default()
    };
    let thick = mesh(&points, options);
    assert_eq!(thick.bounds, Some(Rect::new(-0.5, -2.5, 11.0, 5.0)));
    assert!(
        thick
            .vertices
            .iter()
            .any(|vertex| vertex.position[1] == 1.5 && vertex.color == [0.4, 0.8, 0.2, 0.8])
    );
    assert!(
        thick
            .vertices
            .iter()
            .any(|vertex| vertex.position[1] == 2.5 && vertex.color == [0.0; 4])
    );

    let mut thin = StrokeMesh::new();
    let options = StrokeOptions {
        width: 0.125,
        ..options
    };
    assert!(thin.append_path(path(&points, false).as_path(), options, 2.0, 0.05, None));
    let peak = thin
        .vertices
        .iter()
        .map(|vertex| vertex.color[3])
        .fold(0.0, f32::max);
    assert_eq!(peak, 0.2);
    assert_eq!(thin.bounds.unwrap().height, 1.0);
    assert_valid_mesh(&thin);
}

#[test]
fn stroke_gradients_follow_length_back_through_the_same_x_and_sample_inner_ramp_stops() {
    let red = Color::from_linear(1.0, 0.0, 0.0, 1.0);
    let blue = Color::from_linear(0.0, 0.0, 1.0, 1.0);
    let options = StrokeOptions {
        width: 2.0,
        paint: StrokePaint::Gradient {
            start: red,
            end: blue,
        },
        ..Default::default()
    };
    let mut builder = path(
        &[[0.0, 0.0], [100.0, 0.0], [100.0, 30.0], [0.0, 30.0]],
        false,
    );
    builder.move_to([0.0, 50.0]).line_to([20.0, 50.0]);
    let mut mesh = StrokeMesh::new();
    assert!(mesh.append_path(builder.as_path(), options, 1.0, 0.05, None));
    for (location, amount) in [
        ([100.5, -0.5], 100.0 / 250.0),
        ([100.5, 30.5], 130.0 / 250.0),
    ] {
        let color = mesh
            .vertices
            .iter()
            .find(|vertex| vertex.position == location)
            .unwrap()
            .color;
        assert!((color[2] - amount).abs() < 1e-6);
        assert!((color[0] - (1.0 - amount)).abs() < 1e-6);
    }
    assert!(
        mesh.vertices
            .iter()
            .any(|vertex| vertex.position[1] > 49.0 && vertex.color == blue.to_array())
    );

    let mut ramp = GradientRamp::new(Color::BLACK, Color::BLACK).unwrap();
    let middle = ramp.add_stop(0.25).unwrap();
    assert!(ramp.set_color(middle, Color::WHITE));
    mesh.clear();
    assert!(mesh.append_path(
        path(&[[0.0; 2], [100.0, 0.0]], false).as_path(),
        StrokeOptions {
            paint: StrokePaint::Ramp(&ramp),
            ..options
        },
        1.0,
        0.05,
        None
    ));
    assert!(
        mesh.vertices
            .iter()
            .any(|vertex| (vertex.position[0] - 25.0).abs() <= 0.5 && vertex.color == [1.0; 4])
    );
}

#[test]
fn caps_and_joins_have_distinct_geometry_and_miter_limit_bevels_acute_spikes() {
    let line = [[0.0; 2], [10.0, 0.0]];
    let options = StrokeOptions {
        width: 4.0,
        ..Default::default()
    };
    let butt = mesh(
        &line,
        StrokeOptions {
            line_cap: StrokeLineCap::Butt,
            ..options
        },
    );
    let round = mesh(
        &line,
        StrokeOptions {
            line_cap: StrokeLineCap::Round,
            ..options
        },
    );
    let square = mesh(
        &line,
        StrokeOptions {
            line_cap: StrokeLineCap::Square,
            ..options
        },
    );
    assert_eq!(butt.bounds.unwrap().x, -0.5);
    assert_eq!(round.bounds.unwrap().x, -2.5);
    assert_eq!(square.bounds.unwrap().x, -2.5);
    assert!(round.indices.len() > square.indices.len());
    assert!(
        square
            .vertices
            .iter()
            .any(|vertex| vertex.position == [-2.5, -2.5])
    );
    assert!(
        !round
            .vertices
            .iter()
            .any(|vertex| vertex.position == [-2.5, -2.5])
    );

    let bend = [[0.0; 2], [10.0, 0.0], [10.0, 10.0]];
    let miter = mesh(&bend, options);
    let bevel = mesh(
        &bend,
        StrokeOptions {
            line_join: StrokeLineJoin::Bevel,
            ..options
        },
    );
    let round = mesh(
        &bend,
        StrokeOptions {
            line_join: StrokeLineJoin::Round,
            ..options
        },
    );
    assert!(
        miter
            .vertices
            .iter()
            .any(|vertex| vertex.position == [12.5, -2.5])
    );
    assert!(
        !bevel
            .vertices
            .iter()
            .any(|vertex| vertex.position == [12.5, -2.5])
    );
    assert!(round.indices.len() > bevel.indices.len());
    let acute = [[0.0; 2], [10.0, 0.0], [0.0, 0.25]];
    let clamped = mesh(&acute, options);
    let bevel = mesh(
        &acute,
        StrokeOptions {
            line_join: StrokeLineJoin::Bevel,
            ..options
        },
    );
    assert_eq!(clamped.vertices, bevel.vertices);
    assert_eq!(clamped.indices, bevel.indices);
}

#[test]
fn dash_phase_carries_through_vertices_and_subpaths_without_caps_at_internal_joins() {
    let mut builder = path(&[[0.0; 2], [5.0, 0.0], [12.0, 0.0]], false);
    builder.move_to([20.0, 0.0]).line_to([28.0, 0.0]);
    let generate = |phase| {
        let mut mesh = StrokeMesh::new();
        let dash = Some(StrokeDash {
            dash_len: 3.0,
            gap_len: 2.0,
            phase,
        });
        let options = StrokeOptions {
            width: 2.0,
            dash,
            ..Default::default()
        };
        assert!(mesh.append_path(builder.as_path(), options, 1.0, 0.05, None));
        assert_valid_mesh(&mesh);
        mesh
    };
    let positive = generate(1.0);
    let negative = generate(-4.0);
    assert_eq!(positive.vertices, negative.vertices);
    let mut cap_positions: Vec<_> = positive
        .vertices
        .iter()
        .filter(|vertex| vertex.color == [0.0; 4] && vertex.position[1] == 0.5)
        .map(|vertex| vertex.position[0])
        .collect();
    cap_positions.sort_by(f32::total_cmp);
    for boundary in [-0.5, 2.5, 3.5, 7.5, 8.5, 12.5, 21.5, 25.5, 26.5, 28.5] {
        assert!(
            cap_positions.contains(&boundary),
            "missing cap at {boundary}: {cap_positions:?}"
        );
    }
    assert!(!cap_positions.contains(&4.5) && !cap_positions.contains(&5.5));

    let closed = path(&[[0.0; 2], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]], true);
    let mut mesh = StrokeMesh::new();
    let dash = Some(StrokeDash {
        dash_len: 5.0,
        gap_len: 2.0,
        phase: 3.5,
    });
    let options = StrokeOptions {
        width: 2.0,
        dash,
        ..Default::default()
    };
    assert!(mesh.append_path(closed.as_path(), options, 1.0, 0.05, None));
    assert_valid_mesh(&mesh);
    assert!(
        mesh.vertices
            .iter()
            .any(|vertex| vertex.position == [-1.5, -1.5])
    );
}

#[test]
fn cusps_degenerate_inputs_and_culling_keep_the_batch_finite() {
    for line_join in [
        StrokeLineJoin::Miter,
        StrokeLineJoin::Round,
        StrokeLineJoin::Bevel,
    ] {
        let points = [
            [0.0; 2],
            [10.0, 0.0],
            [10.0, 0.0],
            [0.0; 2],
            [10.0, 0.01],
            [0.0, -0.01],
        ];
        let mesh = mesh(
            &points,
            StrokeOptions {
                width: 4.0,
                line_join,
                ..Default::default()
            },
        );
        assert!(mesh.bounds.unwrap().width < 16.0);
    }
    let options = StrokeOptions {
        width: 4.0,
        ..Default::default()
    };
    let mut mesh = StrokeMesh::new();
    let cull = Some(Rect::new(0.0, 0.0, 30.0, 30.0));
    let outside = path(&[[-100.0, -200.0], [-100.0, 50.0]], false);
    assert!(!mesh.append_path(outside.as_path(), options, 1.0, 0.05, cull));
    assert_eq!(mesh.vertices.capacity(), 0);
    assert!(mesh.bounds.is_none());
    let fringe = path(&[[-2.0, 5.0], [-2.0, 25.0]], false);
    assert!(mesh.append_path(fringe.as_path(), options, 1.0, 0.05, cull));
    let count = mesh.indices.len();
    let mut builder = PathBuilder::new();
    builder
        .move_to([5.0; 2])
        .cubic_to([f32::NAN, 2.0], [0.0; 2], [5.0; 2])
        .line_to([5.0; 2]);
    assert!(!mesh.append_path(builder.as_path(), options, 1.0, f32::NAN, cull));
    assert!(!mesh.append_path(fringe.as_path(), options, f32::NAN, 0.05, cull));
    let invalid = StrokeOptions {
        width: f32::INFINITY,
        ..options
    };
    assert!(!mesh.append_path(fringe.as_path(), invalid, 1.0, 0.05, cull));
    assert_eq!(mesh.indices.len(), count);
    assert_valid_mesh(&mesh);
}

#[test]
fn a_thousand_animated_wires_reuse_one_mesh_and_emit_one_atlas_free_draw() {
    let viewport = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    let mut mesh = StrokeMesh::new();
    let mut list = DrawList::new();
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut warmed = None;
    for frame in 0..12 {
        mesh.clear();
        list.clear();
        vertices.clear();
        indices.clear();
        for wire in 0..1000 {
            let x = (wire % 20) as f32 * 90.0 + if wire % 10 == 0 { 2200.0 } else { 0.0 };
            let y = (wire / 20) as f32 * 21.0;
            let wave = (frame as f32 * 0.3 + wire as f32).sin() * 7.0;
            let mut builder = PathBuilder::new();
            builder.move_to([x, y]).cubic_to(
                [x + 70.0, y + wave],
                [x + 9.0, y + 9.0 - wave],
                [x + 80.0, y + 11.0],
            );
            let emitted = mesh.append_path(
                &builder.build(),
                StrokeOptions {
                    width: 2.0,
                    ..StrokeOptions::default()
                },
                1.0,
                0.25,
                Some(viewport),
            );
            assert_eq!(emitted, wire % 10 != 0);
        }
        assert_valid_mesh(&mesh);
        assert!(mesh.emit_vertex_pulled_material(&mut list, MaterialId(7), 12, 0.75));
        let [
            DrawCmd::CustomMaterial {
                vertex_count,
                payload,
                opacity,
                ..
            },
        ] = list.commands()
        else {
            panic!("expected one continuous vertex-pulled draw");
        };
        assert_eq!(*vertex_count as usize, mesh.indices.len());
        assert_eq!(*opacity, 0.75);
        assert_eq!(
            list.material_payload(*payload),
            Some(12_u32.to_le_bytes().as_slice())
        );
        assert!(list.icons().is_empty() && list.glyphs().is_empty());
        mesh.append_vertex_bytes(&mut vertices);
        mesh.append_index_bytes(&mut indices);
        assert_eq!(vertices.len(), mesh.vertices.len() * 24);
        assert_eq!(indices.len(), mesh.indices.len() * 4);
        assert_eq!(&vertices[..24], &mesh.vertices[0].to_bytes());
        assert_eq!(&indices[..4], &mesh.indices[0].to_le_bytes());
        let capacities = (
            mesh.vertices.capacity(),
            mesh.indices.capacity(),
            vertices.capacity(),
            indices.capacity(),
        );
        if frame == 3 {
            warmed = Some(capacities);
        }
        if let Some(expected) = warmed {
            assert_eq!(capacities, expected);
        }
    }
    assert!(mesh.bounds.unwrap().x + mesh.bounds.unwrap().width < 1920.0);
}

#[test]
fn layers_share_the_same_upload_with_distinct_index_ranges_and_local_bounds() {
    let mut mesh = StrokeMesh::new();
    let mut list = DrawList::new();
    assert!(mesh.finish_batch().is_none());
    let mut layers = Vec::new();
    for y in [10.0, 100.0] {
        let line = path(&[[2.0, y], [12.0, y]], false);
        assert!(mesh.append_path(line.as_path(), StrokeOptions::default(), 1.0, 0.25, None));
        let layer = mesh.finish_batch().unwrap();
        assert_eq!(layer.bounds, Rect::new(1.5, y - 1.0, 11.0, 2.0));
        layers.push(layer);
        assert!(mesh.finish_batch().is_none());
    }
    let [first, second] = layers.try_into().unwrap();
    assert_eq!(first.indices.end, second.indices.start);
    assert_eq!(second.indices.end as usize, mesh.indices.len());
    let stream_offset = (mesh.vertices.len() * 6) as u32;
    for layer in [first, second] {
        assert!(!layer.emit_vertex_pulled_material(&mut list, MaterialId(9), u32::MAX, 1.0));
        assert!(layer.emit_vertex_pulled_material(&mut list, MaterialId(9), stream_offset, 1.0));
        let DrawCmd::CustomMaterial {
            payload,
            vertex_count,
            bounds,
            ..
        } = *list.commands().last().unwrap()
        else {
            panic!("expected a layer draw");
        };
        assert_eq!(bounds, layer.bounds);
        assert_eq!(vertex_count, layer.indices.end - layer.indices.start);
        assert_eq!(
            list.material_payload(payload),
            Some(
                (stream_offset + layer.indices.start)
                    .to_le_bytes()
                    .as_slice()
            )
        );
    }
    mesh.clear();
    assert!(mesh.finish_batch().is_none());
}
