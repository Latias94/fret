use fret_render::{
    ClipShape, Color, Corners, DrawCmd, DrawList, NineSliceInsets, QuadDecoration, Rect, UiSurface,
};
use fret_wgpu::WgpuUiRenderer;
use glam::Mat4;

use super::{
    BLUE, GREEN, RED, SURFACE, TARGET, WORLD_TARGET, at, headless_gpu, projection, quad,
    render_pixels,
};

#[test]
fn quad_opacity_fades_opaque_fill_and_border_once() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    for (x, border_width) in [(16.0, 4.0), (56.0, 0.0)] {
        list.push(DrawCmd::SdfQuad {
            bounds: Rect::new(x, 16.0, 24.0, 24.0),
            fill: Color::WHITE,
            border_color: Color::BLACK,
            border_width: NineSliceInsets::all(border_width),
            corners: Corners::default(),
            shadow_blur: 0.0,
            decoration: None,
            opacity: 0.5,
        });
    }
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
    assert_pixel_near(&pixels, 17, 28, [0, 0, 0, 128]);
    assert_pixel_near(&pixels, 28, 28, [128; 4]);
    assert_pixel_near(&pixels, 68, 28, [128; 4]);
}

#[test]
fn translucent_quad_decorations_composite_before_opacity() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let decoration = list.push_decoration(QuadDecoration {
        rim_color: BLUE.modulate_alpha(0.5),
        ring_color: BLUE.modulate_alpha(0.5),
        ring_width: 2.0,
        ring_offset: 2.0,
        shadow_offset: [6.0, 0.0],
        shadow_color: Color::WHITE.modulate_alpha(0.5),
        ..QuadDecoration::default()
    });
    list.push(DrawCmd::SdfQuad {
        bounds: Rect::new(32.0, 32.0, 32.0, 24.0),
        fill: GREEN.modulate_alpha(0.5),
        border_color: RED.modulate_alpha(0.5),
        border_width: NineSliceInsets::all(4.0),
        corners: Corners::default(),
        shadow_blur: 0.0,
        decoration: Some(decoration),
        opacity: 0.5,
    });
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
    // The left border and the rightmost shadow pixel each have one 50% paint layer.
    assert_pixel_near(&pixels, 33, 44, [64, 0, 0, 64]);
    assert_pixel_near(&pixels, 69, 44, [64; 4]);
    // Border over shadow, then contact over shadow just beyond the quad.
    assert_pixel_near(&pixels, 62, 44, [96, 32, 32, 96]);
    assert_pixel_near(&pixels, 64, 44, [32, 32, 32, 96]);
    // The rim covers the fill, with the shifted shadow behind both.
    assert_pixel_near(&pixels, 46, 36, [16, 48, 80, 112]);
    assert_pixel_near(&pixels, 28, 44, [0, 0, 64, 64]);
    assert_pixel_near(&pixels, 67, 44, [32, 32, 96, 96]);
}

#[test]
fn rotated_quad_antialiases_both_sides_of_the_edge_at_one_sample() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let rotation = Mat4::from_translation(glam::vec3(64.0, 32.4, 0.0))
        * Mat4::from_rotation_z(std::f32::consts::FRAC_PI_4)
        * Mat4::from_scale(glam::Vec3::splat(0.125));
    let mut list = DrawList::new();
    list.push(DrawCmd::PushTransform(rotation.to_cols_array_2d()));
    list.push(quad(Rect::new(0.0, 0.0, 160.0, 160.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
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
    // The sample centers sit 0.283 px outside and 0.424 px inside the rotated edge.
    assert_pixel_near(&pixels, 71, 39, [55; 4]);
    assert_pixel_near(&pixels, 71, 40, [236; 4]);
    assert_eq!(at(&pixels, 71, 38), [0; 4]);
    assert_eq!(at(&pixels, 63, 46), [255; 4]);
}

#[test]
fn scaled_quad_keeps_its_antialiasing_fringe_inside_a_clip() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let transform = Mat4::from_translation(glam::vec3(100.75, 20.0, 0.0))
        * Mat4::from_scale(glam::Vec3::splat(0.125));
    let mut list = DrawList::new();
    // The clip contains only the antialiasing fringe, not the unpadded geometry.
    list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
        96.0, 16.0, 4.53125, 32.0,
    ))));
    list.push(DrawCmd::PushTransform(transform.to_cols_array_2d()));
    list.push(quad(Rect::new(0.0, 0.0, 112.0, 160.0), Color::WHITE));
    list.push(DrawCmd::PopTransform);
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
    assert_pixel_near(&pixels, 100, 28, [64; 4]);
    assert_eq!(at(&pixels, 101, 28), [0; 4]);
}

#[test]
fn tilted_world_quad_uses_attachment_pixels_for_single_sample_antialiasing() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut state = renderer.create_pass_state();
    let model = Mat4::from_translation(glam::vec3(0.05, 0.02, -3.0))
        * Mat4::from_rotation_z(0.35)
        * Mat4::from_rotation_y(70_f32.to_radians());
    let surface = UiSurface::WorldSpace3D {
        width: 1024.0,
        height: 1024.0,
        pixels_per_unit: 512.0,
        model_matrix: model.to_cols_array_2d(),
    };
    let mut list = DrawList::new();
    list.push(quad(Rect::new(128.0, 224.0, 768.0, 576.0), Color::WHITE));
    renderer
        .prepare(&mut state, &queue, &list, WORLD_TARGET, surface)
        .unwrap();
    let perspective =
        glam::camera::rh::proj::directx::perspective(60_f32.to_radians(), 1.0, 0.1, 10.0);
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [perspective.to_cols_array_2d()],
        (WORLD_TARGET, None),
    );
    // Both samples lie about 0.33 attachment pixels outside the near and far edges.
    for (x, y) in [(50, 56), (71, 56)] {
        let pixel = at(&pixels, x, y);
        assert!(
            (36..=52).contains(&pixel[3]),
            "edge pixel ({x}, {y}) was {pixel:?}"
        );
    }
    assert_eq!(at(&pixels, 64, 64), [255; 4]);
    assert_eq!(at(&pixels, 44, 56), [0; 4]);
}

fn assert_pixel_near(pixels: &[[u8; 4]], x: u32, y: u32, expected: [u8; 4]) {
    let actual = at(pixels, x, y);
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(actual, expected)| actual.abs_diff(expected) <= 1),
        "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
    );
}
