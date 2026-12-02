use std::f32::consts::FRAC_PI_3;

use fret_core::{
    NodeKind, NodeStyle, Transform2d, UiTree,
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{ClipPolygon, Color, DrawCmd, DrawList, Rect};
use fret_wgpu::{UiRenderPass, WgpuUiRenderer};
use glam::{Mat4, vec3, vec4};

use super::{
    IDENTITY, SIDE, SURFACE, TARGET, at, headless_gpu, projection, quad, read_pixels,
    record_pixels, render_pixels,
};

fn edge_distances<const VERTICES: usize>(
    polygon: &[[f32; 2]; VERTICES],
    [x, y]: [f32; 2],
) -> [f32; VERTICES] {
    std::array::from_fn(|index| {
        let [start_x, start_y] = polygon[index];
        let [end_x, end_y] = polygon[(index + 1) % VERTICES];
        let dx = end_x - start_x;
        let dy = end_y - start_y;
        (dx * (y - start_y) - dy * (x - start_x)) / dx.hypot(dy)
    })
}

#[test]
fn transformed_convex_polygon_antialiases_both_sides_of_its_diagonal() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let vertices = [[0.0, 0.0], [54.0, 0.0], [0.0, 46.0]];
    let skew = Mat4::from_cols_array_2d(&[
        [1.0, -0.15, 0.0, 0.0],
        [0.28, 1.0, 0.0, 0.0],
        IDENTITY[2],
        IDENTITY[3],
    ]);
    let affine = Mat4::from_translation(vec3(28.2, 24.3, 0.0)) * Mat4::from_rotation_z(0.26) * skew;
    let mut perspective = IDENTITY;
    perspective[0][3] = 1.0 / 80.0;
    perspective[1][3] = -1.0 / 160.0;
    for (label, transform) in [
        ("rotated and skewed", affine),
        (
            "also projective",
            affine * Mat4::from_cols_array_2d(&perspective),
        ),
    ] {
        let mut list = DrawList::new();
        list.push_transform(transform.to_cols_array_2d());
        list.push_clip_polygon(ClipPolygon::new(&vertices).unwrap());
        list.push(DrawCmd::PopTransform);
        list.push(quad(
            Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32),
            Color::WHITE,
        ));
        list.push(DrawCmd::PopClip);
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        let pixels = render_pixels(
            &device,
            &queue,
            &renderer,
            &state,
            [projection()],
            (TARGET, None),
        );

        let polygon = vertices.map(|[x, y]| {
            let position = transform * vec4(x, y, 0.0, 1.0);
            [position.x / position.w, position.y / position.w]
        });
        let mut fringe = [0; 2];
        for y in 0..SIDE {
            for x in 0..SIDE {
                let [first, diagonal, last] =
                    edge_distances(&polygon, [x as f32 + 0.5, y as f32 + 0.5]);
                let margin = first.min(diagonal).min(last);
                let actual = at(&pixels, x, y);
                if margin >= 1.0 {
                    assert_eq!(actual, [255; 4], "{label}, interior ({x}, {y})");
                } else if margin <= -1.0 {
                    assert_eq!(actual, [0; 4], "{label}, exterior ({x}, {y})");
                } else if first.min(last) > 2.0 && (0.1..0.4).contains(&diagonal.abs()) {
                    let expected = ((0.5 + diagonal) * 255.0).round() as u8;
                    assert!(
                        actual
                            .into_iter()
                            .all(|channel| channel.abs_diff(expected) <= 4),
                        "{label}, diagonal fringe ({x}, {y}): got {actual:?}, expected {expected}"
                    );
                    fringe[usize::from(diagonal > 0.0)] += 1;
                }
            }
        }
        assert!(
            fringe.into_iter().all(|count| count >= 4),
            "{label}: both sides of the diagonal need subpixel samples, got {fringe:?}"
        );
    }
}

#[test]
fn retained_x_and_y_rotations_project_to_the_expected_screen_quadrilaterals() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.background = Color::WHITE),
    );
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(32.0, 32.0, 64.0, 64.0))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let sine = 3.0_f32.sqrt() * 0.5;
    let camera_distance = 96.0;
    let depth_offset = 8.0;
    for (label, rotate_x, rotate_y) in [("Rx", FRAC_PI_3, 0.0), ("Ry", 0.0, FRAC_PI_3)] {
        tree.node_mut(root)
            .unwrap()
            .set_transform(Transform2d {
                rotate_x,
                rotate_y,
                perspective: camera_distance,
                translate_z: depth_offset,
                ..Default::default()
            })
            .unwrap();
        extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
        renderer
            .prepare(&mut state, &queue, &list, TARGET, SURFACE)
            .unwrap();
        let mut encoder = device.create_command_encoder(&Default::default());
        let readback = record_pixels(&device, &mut encoder, TARGET, None, |pass| {
            renderer
                .render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2]))
                .unwrap();
        });
        let pixels = read_pixels(&device, queue.submit([encoder.finish()]), &readback);

        let projected =
            [[-32.0, -32.0], [32.0, -32.0], [32.0, 32.0], [-32.0, 32.0]].map(|[x, y]| {
                let [horizontal, vertical, depth] = if rotate_x != 0.0 {
                    [x, 0.5 * y, sine * y]
                } else {
                    [0.5 * x, y, -sine * x]
                };
                let magnification = camera_distance / (camera_distance - (depth + depth_offset));
                [
                    64.0 + horizontal * magnification,
                    64.0 + vertical * magnification,
                ]
            });
        for y in 0..SIDE {
            for x in 0..SIDE {
                let margin = edge_distances(&projected, [x as f32 + 0.5, y as f32 + 0.5])
                    .into_iter()
                    .fold(f32::INFINITY, f32::min);
                let expected = if margin >= 1.0 {
                    [255; 4]
                } else if margin <= -1.0 {
                    [0; 4]
                } else {
                    continue;
                };
                assert_eq!(at(&pixels, x, y), expected, "{label} at ({x}, {y})");
            }
        }
    }
}
