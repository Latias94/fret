use std::f32::consts::{FRAC_PI_2, TAU};

use fret_canvas::{CanvasCmd, Painter2D, Stroke, flatten_arc, flatten_cubic};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Homography2d, MaterialId, Rect};
use zeno::{Mask, Transform};

#[test]
fn reused_union_scratch_preserves_complete_triangle_order() {
    let mut painter = Painter2D::new();
    let points = [[0.0, 0.0], [0.0, 0.0], [10.0, 8.0], [2.0, 8.0], [12.0, 0.0]];
    let first = CanvasCmd::Polyline {
        points: points.to_vec(),
        stroke_width: 2.0,
        color: Color::WHITE,
        closed: true,
    };
    let second = CanvasCmd::Polyline {
        points: vec![[32.0, 0.0], [8.0, 8.0], [14.0, 4.0]],
        stroke_width: 3.0,
        color: Color::BLACK,
        closed: false,
    };
    let tessellate = |commands: &[CanvasCmd]| {
        let mut painter = Painter2D::new();
        let mut triangles = Vec::new();
        for command in commands {
            painter.push(command.clone());
        }
        painter.tessellate(0.25, &mut triangles);
        triangles
    };
    let expected = [
        tessellate(std::slice::from_ref(&first)),
        tessellate(std::slice::from_ref(&second)),
    ]
    .concat();
    assert!(expected.len() > 2);
    painter.push(first);
    painter.push(second);
    let mut output = Vec::new();
    for _ in 0..5 {
        output.clear();
        painter.tessellate(0.25, &mut output);
        assert_eq!(output, expected);
    }
}

#[test]
fn flattening_adapts_to_tolerance_and_preserves_endpoints() {
    let controls = [[0.0, 0.0], [0.0, 100.0], [100.0, 100.0], [100.0, 0.0]];
    let coarse = flatten_cubic(controls, 5.0);
    let fine = flatten_cubic(controls, 0.1);
    assert!(fine.len() > coarse.len());
    assert_eq!(fine.first(), Some(&controls[0]));
    assert_eq!(fine.last(), Some(&controls[3]));
    assert!(fine.contains(&[50.0, 75.0]));
    let backtracking = flatten_cubic([[0.0, 0.0], [10.0, 0.0], [10.0, 0.0], [0.0, 0.0]], 0.1);
    assert!(backtracking.contains(&[7.5, 0.0]));
    assert!(flatten_cubic(controls, f32::MIN_POSITIVE).len() <= 4097);

    let arc = flatten_arc([30.0, 20.0], 10.0, 0.0, -FRAC_PI_2, 0.05);
    assert_eq!(arc[0], [40.0, 20.0]);
    let last = arc.last().unwrap();
    assert!((last[0] - 30.0).abs() < 1e-5 && (last[1] - 10.0).abs() < 1e-5);
    for pair in arc.windows(2) {
        let center_distance =
            ((pair[0][0] + pair[1][0]) * 0.5 - 30.0).hypot((pair[0][1] + pair[1][1]) * 0.5 - 20.0);
        assert!(10.0 - center_distance <= 0.05001);
    }
    let full = flatten_arc([0.0; 2], f32::MAX / 4.0, 0.0, TAU, 0.01);
    assert!(full.len() <= 1025);
    assert_eq!(full.first(), full.last());
}

#[test]
fn dashed_phase_is_periodic_and_carries_across_path_edges() {
    let spans = |phase| {
        let mut painter = Painter2D::new();
        painter.push(CanvasCmd::DashedStroke {
            points: vec![[0.0, 0.0], [5.0, 0.0], [12.0, 0.0]],
            dash_len: 3.0,
            gap_len: 2.0,
            phase,
            stroke_width: 2.0,
            color: Color::WHITE,
        });
        let mut list = DrawList::new();
        painter.emit_draw_list(&mut list, 0.25);
        list.commands()
            .iter()
            .map(|command| match command {
                DrawCmd::SdfQuad { bounds, .. } => (bounds.x, bounds.x + bounds.width),
                _ => panic!("unexpected command {command:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        spans(1.0),
        [(0.0, 2.0), (4.0, 5.0), (5.0, 7.0), (9.0, 12.0)]
    );
    assert_eq!(spans(-4.0), spans(6.0));
}

#[test]
fn a_concave_polygon_has_the_correct_mesh_area_in_both_windings() {
    let mut points = vec![
        [0.0, 0.0],
        [2.0, 0.0],
        [4.0, 0.0],
        [4.0, 4.0],
        [2.0, 2.0],
        [0.0, 4.0],
        [0.0, 0.0],
    ];
    for _ in 0..2 {
        let mut painter = Painter2D::new();
        painter.push(CanvasCmd::Polygon {
            points: points.clone(),
            fill_color: Color::WHITE,
            stroke: None,
        });
        let mut mesh = Vec::new();
        painter.tessellate(0.25, &mut mesh);
        assert_eq!(mesh.len(), 3);
        let mut area = 0.0;
        for triangle in mesh {
            let [[ax, ay], [bx, by], [cx, cy]] = triangle.points;
            let doubled = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
            assert!(doubled > 0.0);
            area += doubled * 0.5;
        }
        assert_eq!(area, 12.0);
        points.reverse();
    }
}

#[test]
fn convex_fills_use_one_clip_and_complex_fills_use_one_mask_per_opacity() {
    let convex = vec![[0.0, 0.0], [12.0, 0.0], [12.0, 12.0], [0.0, 12.0]];
    let concave = vec![
        [0.0, 0.0],
        [12.0, 0.0],
        [12.0, 4.5],
        [4.5, 4.5],
        [4.5, 12.0],
        [0.0, 12.0],
    ];
    let decagon: Vec<_> = (0..10)
        .map(|index| {
            let (sin, cos) = (TAU * index as f32 / 10.0).sin_cos();
            [10.0 * cos, 10.0 * sin]
        })
        .collect();
    for alpha in [1.0, 0.5] {
        let color = Color::WHITE.modulate_alpha(alpha);
        let draw = |points| {
            let mut painter = Painter2D::new();
            painter.push(CanvasCmd::Polygon {
                points,
                fill_color: color,
                stroke: None,
            });
            let mut list = DrawList::new();
            painter.emit_draw_list(&mut list, 0.25);
            list
        };
        assert!(
            matches!(draw(convex.clone()).commands(), [DrawCmd::PushClip(ClipShape::Polygon(_)), DrawCmd::SdfQuad { fill, .. }, DrawCmd::PopClip] if *fill == color)
        );
        let list = draw(concave.clone());
        let path = mask_path(&list, color);
        assert_eq!(mask_paths(path), vec![concave.clone()]);
        let coverage = mask_pixels(path, [0.0; 2]);
        assert_eq!(coverage[2][6], 255);
        assert_eq!(f32::from(coverage[2][6]) * alpha / 255.0, alpha);
        assert!((126..=129).contains(&coverage[7][4]));
        assert_eq!(coverage[7][6], 0);
        assert_eq!(
            mask_paths(mask_path(&draw(decagon.clone()), color)),
            vec![decagon.clone()]
        );
    }
}

#[test]
fn bevel_join_covers_outer_corner_and_partitions_inner_corner_once() {
    for alpha in [1.0, 0.5] {
        let mut painter = Painter2D::new();
        let color = Color::WHITE.modulate_alpha(alpha);
        painter.push(CanvasCmd::Polyline {
            points: vec![[0.0, 0.0], [8.0, 0.0], [8.0, 8.0]],
            stroke_width: 4.0,
            color,
            closed: false,
        });
        let mut mesh = Vec::new();
        painter.tessellate(0.25, &mut mesh);
        let outlines: Vec<_> = mesh
            .iter()
            .map(|triangle| triangle.points.to_vec())
            .collect();
        let area: f32 = mesh
            .iter()
            .map(|triangle| {
                let [first, second, third] = triangle.points;
                oriented_area(first, second, third) * 0.5
            })
            .sum();
        assert!((area - 62.0).abs() < 1e-5);
        let hits = |point| {
            mesh.iter()
                .filter(|triangle| {
                    let [first, second, third] = triangle.points;
                    [(first, second), (second, third), (third, first)]
                        .into_iter()
                        .all(|(start, end)| oriented_area(start, end, point) > 0.0)
                })
                .count()
        };
        assert_eq!(hits([8.75, -0.5]), 1);
        assert_eq!(hits([7.75, 1.125]), 1);
        assert_eq!(hits([9.75, -1.75]), 0);
        assert!(mesh.iter().all(|triangle| triangle.color == color));

        let mut list = DrawList::new();
        painter.emit_draw_list(&mut list, 0.25);
        let path = mask_path(&list, color);
        assert_eq!(mask_paths(path), outlines);
        let coverage = mask_pixels(path, [0.0, 2.0]);
        assert_eq!(coverage[2][7], 255);
        assert_eq!(coverage[1][8], 255);
        assert!((126..=129).contains(&coverage[1][9]));
        assert_eq!(coverage[0][9], 0);
    }
}

fn mask_path(list: &DrawList, color: Color) -> &str {
    let [
        DrawCmd::GlyphRun {
            source: fret_render::GlyphRunSource::Icon { index, bounds },
            color: emitted,
            ..
        },
    ] = list.commands()
    else {
        panic!("expected one tinted path mask, got {:?}", list.commands());
    };
    assert_eq!(*emitted, color);
    assert_valid_bounds(*bounds);
    let [path] = list.icons()[*index as usize].paths() else {
        panic!("expected one compound path");
    };
    assert_eq!(path.style, fret_render::IconStyle::Fill);
    &path.data
}

fn mask_pixels(path: &str, offset: [f32; 2]) -> [[u8; 16]; 16] {
    let mut pixels = [[0; 16]; 16];
    Mask::new(path)
        .transform(Some(Transform::translation(offset[0], offset[1])))
        .size(16, 16)
        .render_into(pixels.as_flattened_mut(), Some(16));
    pixels
}

fn mask_paths(path: &str) -> Vec<Vec<[f32; 2]>> {
    path.split('Z')
        .filter(|path| !path.trim().is_empty())
        .map(|path| {
            let mut words = path.split_ascii_whitespace();
            let mut points = Vec::new();
            while let Some(command) = words.next() {
                assert!(matches!(command, "M" | "L"));
                points.push([
                    words.next().unwrap().parse().unwrap(),
                    words.next().unwrap().parse().unwrap(),
                ]);
            }
            points
        })
        .collect()
}

fn oriented_area(start: [f32; 2], end: [f32; 2], point: [f32; 2]) -> f32 {
    (end[0] - start[0]) * (point[1] - start[1]) - (end[1] - start[1]) * (point[0] - start[0])
}

#[test]
fn stock_and_material_paths_emit_finite_geometry_in_paint_order() {
    let tint = Color::from_linear(2.0, 0.5, 0.25, 0.75);
    let mut painter = Painter2D::new();
    painter.push(CanvasCmd::Grid {
        rect: Rect::new(0.0, 0.0, 40.0, 50.0),
        spacing_x: 10.0,
        spacing_y: 10.0,
        origin: [5.0; 2],
        major_every: 2,
        minor_color: Color::BLACK,
        major_color: tint,
        line_width: 1.0,
    });
    painter.push(CanvasCmd::CubicBezier {
        p0: [2.0, 10.0],
        p1: [5.0, 20.0],
        p2: [25.0, 20.0],
        p3: [30.0, 5.0],
        stroke_width: 1.0,
        color: tint,
    });
    painter.push(CanvasCmd::Arc {
        center: [10.0, 10.0],
        radius: 4.0,
        start_angle: 0.0,
        sweep_angle: FRAC_PI_2,
        stroke_width: 1.0,
        color: tint,
    });
    painter.push(CanvasCmd::Polygon {
        points: vec![[1.0, 1.0], [5.0, 1.0], [2.0, 2.0], [1.0, 5.0]],
        fill_color: tint,
        stroke: None,
    });
    painter.push(CanvasCmd::Circle {
        center: [10.0, 10.0],
        radius: 5.0,
        fill_color: tint,
        stroke: Some(Stroke {
            width: 2.0,
            color: Color::BLACK,
        }),
    });
    assert_eq!(painter.commands().len(), 5);

    let mut stock = DrawList::new();
    painter.emit_draw_list(&mut stock, 0.1);
    assert!(stock.is_balanced());
    let mut transform = None;
    let mut stock_bounds = Vec::new();
    for command in stock.commands() {
        match *command {
            DrawCmd::PushTransform(id) => {
                transform = Some(Homography2d::from_mat4_z0(*stock.transform(id).unwrap()))
            }
            DrawCmd::PopTransform => transform = None,
            DrawCmd::SdfQuad { bounds, fill, .. } => {
                assert!(fill.to_array().into_iter().all(f32::is_finite));
                let bounds = transform.map_or(bounds, |project| project.bounds(bounds).unwrap());
                assert_valid_bounds(bounds);
                stock_bounds.push(bounds);
            }
            DrawCmd::PushClip(ClipShape::Polygon(id)) => {
                assert_valid_bounds(stock.clip_polygon(id).unwrap().bounds())
            }
            DrawCmd::GlyphRun {
                source: fret_render::GlyphRunSource::Icon { bounds, .. },
                color,
                ..
            } => {
                assert_valid_bounds(bounds);
                assert_eq!(color, tint);
                stock_bounds.push(bounds);
            }
            DrawCmd::PopClip => (),
            _ => panic!("unexpected command {command:?}"),
        }
    }
    assert_eq!(stock_bounds[0], Rect::new(4.5, 0.0, 1.0, 50.0));
    assert_eq!(stock_bounds.last(), Some(&Rect::new(4.0, 4.0, 12.0, 12.0)));

    let mut mesh = Vec::new();
    painter.tessellate(0.1, &mut mesh);
    let mut materials = DrawList::new();
    painter.emit_material(&mut materials, MaterialId(42), 0.1);
    assert_eq!(materials.commands().len(), mesh.len());
    assert!(mesh.len() > 30);
    for (command, triangle) in materials.commands().iter().zip(mesh) {
        let DrawCmd::CustomMaterial {
            bounds,
            material,
            payload,
            opacity,
            vertex_count,
        } = *command
        else {
            panic!("expected custom material")
        };
        assert_eq!((material, opacity, vertex_count), (MaterialId(42), 1.0, 3));
        assert_valid_bounds(bounds);
        for [x, y] in triangle.points {
            assert!(bounds.contains(x, y));
        }
        let payload = materials.material_payload(payload).unwrap();
        let values: Vec<_> = payload
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        assert_eq!(&values[..6], triangle.points.as_flattened());
        assert_eq!(&values[6..], &triangle.color.to_array());
    }
    painter.clear();
    assert!(painter.commands().is_empty());
}

#[test]
fn invalid_geometry_is_skipped_and_dense_procedural_draws_are_bounded() {
    let mut painter = Painter2D::new();
    painter.push(CanvasCmd::Polyline {
        points: vec![[f32::NAN, 0.0], [0.0, 0.0], [f32::INFINITY, 0.0]],
        stroke_width: 1.0,
        color: Color::WHITE,
        closed: true,
    });
    painter.push(CanvasCmd::Circle {
        center: [f32::MAX, 0.0],
        radius: f32::MAX,
        fill_color: Color::WHITE,
        stroke: None,
    });
    let mut list = DrawList::new();
    painter.emit_draw_list(&mut list, f32::NAN);
    assert!(list.commands().is_empty());

    painter.push(CanvasCmd::Grid {
        rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        spacing_x: 1e-20,
        spacing_y: 1e-20,
        origin: [0.0; 2],
        major_every: 5,
        minor_color: Color::BLACK,
        major_color: Color::WHITE,
        line_width: 1.0,
    });
    painter.emit_draw_list(&mut list, 0.25);
    assert!(!list.commands().is_empty() && list.commands().len() <= fret_canvas::MAX_GRID_LINES);
    assert!(list.is_balanced());
}

fn assert_valid_bounds(bounds: Rect) {
    assert!(
        [
            bounds.x,
            bounds.y,
            bounds.x + bounds.width,
            bounds.y + bounds.height
        ]
        .into_iter()
        .all(f32::is_finite)
    );
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
}
