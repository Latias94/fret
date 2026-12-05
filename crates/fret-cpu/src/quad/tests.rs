use fret_render::{
    Affine2d, BoxShadow, ClipPolygon, Corners, Gradient, GradientStop, QuadDecoration, QuadPaint,
};

use super::{
    BackgroundClip, BorderStyle, BorderWidths, CLEAR, ClipBox, Color, DrawCmd, DrawList, FRAC_PI_2,
    Footprint, GradientColorSpace, Pixel, PixelSnap, Quad, Rect, clip_coverage,
};

const IDENTITY: Footprint = [[1.0, 0.0], [0.0, 1.0]];
const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const GREEN: Color = Color::from_linear(0.0, 1.0, 0.0, 1.0);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 1.0);

fn assert_pixel(actual: Pixel, expected: Pixel) {
    assert!(
        actual
            .into_iter()
            .zip(expected)
            .all(|(actual, expected)| (actual - expected).abs() < 1e-5),
        "pixel {actual:?}, expected {expected:?}"
    );
}

fn add_quad(
    list: &mut DrawList,
    bounds: Rect,
    fill: Color,
    widths: BorderWidths,
    mut paint: QuadPaint,
    decoration: QuadDecoration,
    opacity: f32,
) {
    paint.decoration = Some(list.push_decoration(&decoration));
    list.push_quad(bounds, fill, widths, opacity, paint);
}

fn last_quad(list: &DrawList) -> Quad {
    Quad::new(
        list,
        list.commands().last().unwrap(),
        None,
        IDENTITY,
        |_| true,
    )
    .unwrap()
}

#[test]
fn simple_axis_aligned_quads_snap_and_use_half_open_edges() {
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.25, 0.25, 4.0, 4.0),
        RED,
        BorderWidths::default(),
        0.5,
        QuadPaint::default(),
    );
    let snap = PixelSnap::new(2.0, Affine2d::IDENTITY).unwrap();
    let quad = Quad::new(
        &list,
        &list.commands()[0],
        Some(snap),
        [[0.5, 0.0], [0.0, 0.5]],
        |_| true,
    )
    .unwrap();
    assert_eq!(quad.bounds(), Rect::new(0.5, 0.5, 4.0, 4.0));
    assert_eq!(quad.paint([0.5, 0.5], 0.25), [0.125, 0.0, 0.0, 0.125]);
    assert_eq!(quad.paint([0.49, 1.0], 1.0), CLEAR);
    assert_eq!(quad.paint([1.0, 4.5], 1.0), CLEAR);
    assert_eq!(quad.paint([4.5, 1.0], 1.0), CLEAR);
}

#[test]
fn plain_rectangles_under_rotation_still_antialias() {
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, 12.0, 12.0),
        Color::WHITE,
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );
    let footprint = [[0.8, 0.6], [-0.6, 0.8]];
    let quad = Quad::new(&list, &list.commands()[0], None, footprint, |_| true).unwrap();
    assert_pixel(quad.paint([-0.25, 5.0], 1.0), [0.25; 4]);
    assert_pixel(quad.paint([0.25, 5.0], 1.0), [0.75; 4]);
}

#[test]
fn asymmetric_corner_radii_clamp_and_antialias_independently() {
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, 16.0, 12.0),
        Color::WHITE,
        BorderWidths::default(),
        1.0,
        QuadPaint {
            corners: Corners {
                top_left: 4.0,
                top_right: 0.0,
                bottom_right: 100.0,
                bottom_left: 2.0,
            },
            ..Default::default()
        },
    );
    let quad = last_quad(&list);
    assert_eq!(quad.paint([0.5, 0.5], 1.0), CLEAR);
    assert_eq!(quad.paint([15.5, 0.5], 1.0), [1.0; 4]);
    assert_eq!(quad.paint([15.5, 11.5], 1.0), CLEAR);
    assert_pixel(quad.paint([0.5, 11.5], 1.0), [2.5 - 4.5_f32.sqrt(); 4]);
}

#[test]
fn background_boxes_split_antialiased_fill_and_border() {
    let bounds = Rect::new(0.0, 0.0, 12.0, 12.0);
    let widths = BorderWidths([2.0, 1.0, 3.0, 4.0]);
    let paint = QuadPaint {
        border_color: RED.modulate_alpha(0.5),
        ..Default::default()
    };
    let mut list = DrawList::new();
    for (background_clip, border, edge) in [
        (
            BackgroundClip::BorderBox,
            [0.5, 0.5, 0.0, 1.0],
            [0.25, 0.75, 0.0, 1.0],
        ),
        (
            BackgroundClip::PaddingBox,
            [0.5, 0.0, 0.0, 0.5],
            [0.25, 0.5, 0.0, 0.75],
        ),
    ] {
        let decoration = QuadDecoration {
            background_clip,
            ..Default::default()
        };
        add_quad(&mut list, bounds, GREEN, widths, paint, decoration, 1.0);
        let quad = last_quad(&list);
        assert_pixel(quad.paint([5.5, 0.5], 1.0), border);
        assert_pixel(quad.paint([5.5, 3.0], 1.0), edge);
        assert_pixel(quad.paint([5.5, 5.5], 1.0), GREEN.to_array());
    }

    add_quad(
        &mut list,
        bounds,
        GREEN,
        BorderWidths::all(7.0),
        paint,
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ..Default::default()
        },
        1.0,
    );
    assert_pixel(
        last_quad(&list).paint([6.0, 6.0], 1.0),
        [0.5, 0.0, 0.0, 0.5],
    );
}

#[test]
fn snapped_hairline_border_and_padding_share_the_same_edges() {
    let bounds = Rect::new(0.2, 0.15, 8.1, 8.15);
    let widths = BorderWidths::all(0.1);
    let snap = PixelSnap::new(2.0, Affine2d::IDENTITY).unwrap();
    let footprint = [[0.5, 0.0], [0.0, 0.5]];
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        bounds,
        GREEN,
        widths,
        QuadPaint {
            border_color: RED,
            ..Default::default()
        },
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ..Default::default()
        },
        1.0,
    );
    let quad = Quad::new(&list, &list.commands()[0], Some(snap), footprint, |_| true).unwrap();
    let clip =
        ClipBox::padding_box(bounds, Corners::default(), widths, [true; 2]).resolve(Some(snap));
    assert_pixel(quad.paint([0.25, 4.25], 1.0), RED.to_array());
    assert_eq!(clip_coverage(clip, [0.25, 4.25], footprint), 0.0);
    assert_pixel(quad.paint([0.75, 4.25], 1.0), GREEN.to_array());
    assert_eq!(clip_coverage(clip, [0.75, 4.25], footprint), 1.0);
}

#[test]
fn squeezed_padding_ellipses_match_their_clips() {
    let bounds = Rect::new(3.0, 7.0, 48.0, 40.0);
    let corners = Corners::all(20.0);
    let widths = BorderWidths([31.0, 0.0, 0.0, 4.0]);
    let contour = ClipBox::padding_box(bounds, corners, widths, [true; 2]).resolve(None);
    assert!(contour.is_elliptical() && contour.outer_boundary().is_some());
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        bounds,
        Color::WHITE,
        widths,
        QuadPaint {
            corners,
            ..Default::default()
        },
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ..Default::default()
        },
        1.0,
    );
    let quad = last_quad(&list);
    let mut partial = false;
    for y in 7..47 {
        for x in 32..52 {
            let point = [x as f32 + 0.5, y as f32 + 0.5];
            let coverage = clip_coverage(contour, point, IDENTITY);
            partial |= coverage > 0.0 && coverage < 1.0;
            assert_pixel(quad.paint(point, 1.0), [coverage; 4]);
        }
    }
    assert!(partial);
}

#[test]
fn dashed_borders_keep_the_fill_visible_through_gaps() {
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        Rect::new(0.0, 0.0, 36.0, 28.0),
        GREEN,
        BorderWidths::all(2.0),
        QuadPaint {
            border_color: RED.modulate_alpha(0.5),
            ..Default::default()
        },
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            border_style: BorderStyle::Dashed,
            ..Default::default()
        },
        1.0,
    );
    let quad = last_quad(&list);
    assert_pixel(quad.paint([8.0, 0.5], 1.0), [0.5, 0.5, 0.0, 1.0]);
    assert_pixel(quad.paint([12.0, 0.5], 1.0), GREEN.to_array());
}

#[test]
fn focus_ring_snaps_to_one_pixel_and_skips_ancestor_coverage() {
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        Rect::new(0.0, 0.0, 8.0, 8.0),
        GREEN,
        BorderWidths::default(),
        QuadPaint::default(),
        QuadDecoration {
            ring_width: 0.1,
            ring_offset: 0.2,
            ring_color: BLUE,
            ..Default::default()
        },
        0.5,
    );
    let pixel = 1.0 / 1.5;
    let snap = PixelSnap::new(1.5, Affine2d::IDENTITY).unwrap();
    let quad = Quad::new(
        &list,
        &list.commands()[0],
        Some(snap),
        [[pixel, 0.0], [0.0, pixel]],
        |_| true,
    )
    .unwrap();
    assert_eq!(quad.bounds().x, -pixel);
    assert_pixel(quad.paint([-0.5 * pixel, 4.0], 0.0), [0.0, 0.0, 0.5, 0.5]);
    assert_pixel(quad.paint([0.0, 4.0], 1.0), [0.0, 0.25, 0.25, 0.5]);
    assert_eq!(quad.paint([4.0; 2], 0.0), CLEAR);
}

fn gradient_pixel(gradient: Gradient, point: [f32; 2]) -> Pixel {
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        Rect::new(0.0, 0.0, 40.0, 20.0),
        BLUE,
        BorderWidths::default(),
        QuadPaint::default(),
        QuadDecoration {
            gradient: Some(gradient),
            ..Default::default()
        },
        1.0,
    );
    last_quad(&list).paint(point, 1.0)
}

#[test]
fn gradient_geometry_uses_quad_extents_and_wrapped_conic_angles() {
    let stops = [(0.0, Color::BLACK), (0.5, RED), (1.0, Color::WHITE)]
        .map(|(offset, color)| GradientStop { offset, color });
    let color_space = GradientColorSpace::Linear;
    let linear = Gradient::Linear {
        angle: 0.0,
        stops: stops.into_iter().collect(),
        color_space,
    };
    let radial = Gradient::Radial {
        center: [0.25, 0.5],
        radius: [0.5, 0.25],
        stops: stops.into_iter().collect(),
        color_space,
    };
    let conic = Gradient::Conic {
        center: [0.5; 2],
        start_angle: -FRAC_PI_2,
        stops: stops.into_iter().collect(),
        color_space,
    };
    for (gradient, point) in [
        (linear, [20.0, 10.0]),
        (radial.clone(), [20.0, 10.0]),
        (radial, [10.0, 12.5]),
        (conic.clone(), [20.0, 15.0]),
    ] {
        assert_pixel(gradient_pixel(gradient, point), RED.to_array());
    }
    assert_pixel(gradient_pixel(conic, [20.0, 10.0]), Color::BLACK.to_array());
}

#[test]
fn gradient_stop_order_preserves_hard_stops_and_caps_the_payload() {
    let stops = [
        (1.5, BLUE),
        (0.8, Color::WHITE),
        (0.5, GREEN),
        (0.2, Color::BLACK),
        (0.5, RED),
        (f32::NAN, Color::WHITE),
        (0.125, Color::BLACK),
        (0.95, BLUE),
        (0.5, Color::BLACK),
    ];
    let gradient = Gradient::Linear {
        angle: 0.0,
        stops: stops
            .map(|(offset, color)| GradientStop { offset, color })
            .into_iter()
            .collect(),
        color_space: GradientColorSpace::Linear,
    };
    assert_pixel(
        gradient_pixel(gradient.clone(), [20.0, 10.0]),
        RED.to_array(),
    );
    assert_pixel(
        gradient_pixel(gradient.clone(), [14.0, 10.0]),
        [0.0, 0.5, 0.0, 1.0],
    );
    assert_pixel(gradient_pixel(gradient, [39.0, 10.0]), BLUE.to_array());
}

#[test]
fn gradient_interpolation_uses_each_authored_space_and_premultiplies_stops() {
    for (color_space, midpoint) in [
        (GradientColorSpace::Linear, [0.5, 0.0, 0.5, 1.0]),
        (
            GradientColorSpace::Srgb,
            [0.214_041_14, 0.0, 0.214_041_14, 1.0],
        ),
        (
            GradientColorSpace::Oklab,
            [0.263_734_3, 0.086_571_68, 0.362_824_26, 1.0],
        ),
    ] {
        for (end, expected) in [
            (BLUE, midpoint),
            (BLUE.modulate_alpha(0.0), [0.5, 0.0, 0.0, 0.5]),
        ] {
            let gradient = Gradient::Linear {
                angle: 0.0,
                color_space,
                stops: [
                    GradientStop {
                        offset: 0.0,
                        color: RED,
                    },
                    GradientStop {
                        offset: 1.0,
                        color: end,
                    },
                ]
                .into_iter()
                .collect(),
            };
            assert_pixel(gradient_pixel(gradient, [20.0, 10.0]), expected);
        }
    }
}

#[test]
fn shadow_stacks_preserve_order_and_apply_opacity_after_compositing() {
    let outer = BoxShadow {
        offset: [3.0, 0.0],
        ..Default::default()
    };
    let inset = BoxShadow {
        offset: [2.0, 0.0],
        inset: true,
        ..Default::default()
    };
    let colors = [RED.modulate_alpha(0.5), BLUE.modulate_alpha(0.5)];
    let shadows = colors
        .into_iter()
        .flat_map(|color| [BoxShadow { color, ..outer }, BoxShadow { color, ..inset }]);
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        Rect::new(0.0, 0.0, 16.0, 16.0),
        GREEN,
        BorderWidths::default(),
        QuadPaint::default(),
        QuadDecoration {
            shadows: shadows.collect(),
            ..Default::default()
        },
        0.5,
    );
    let quad = last_quad(&list);
    assert_eq!(quad.bounds(), Rect::new(-3.0, -3.0, 22.0, 22.0));
    assert_pixel(quad.paint([17.5, 8.0], 1.0), [0.125, 0.0, 0.25, 0.375]);
    assert_pixel(quad.paint([17.5, 8.0], 0.5), [0.0625, 0.0, 0.125, 0.1875]);
    assert_pixel(quad.paint([0.5, 8.0], 1.0), [0.125, 0.125, 0.25, 0.5]);
    assert_pixel(quad.paint([2.0, 8.0], 1.0), [0.09375, 0.28125, 0.125, 0.5]);
    assert_pixel(quad.paint([6.5, 8.0], 1.0), [0.0, 0.5, 0.0, 0.5]);
}

#[test]
fn coincident_sharp_inset_hole_leaves_partial_padding_pixels_untinted() {
    let mut list = DrawList::new();
    add_quad(
        &mut list,
        Rect::new(0.0, 0.0, 20.0, 16.0),
        Color::WHITE,
        BorderWidths([3.0, 2.0, 1.0, 2.0]),
        QuadPaint {
            corners: Corners::all(6.0),
            ..Default::default()
        },
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            shadows: [BoxShadow {
                inset: true,
                color: BLUE,
                ..Default::default()
            }]
            .into_iter()
            .collect(),
            ..Default::default()
        },
        1.0,
    );
    assert_pixel(last_quad(&list).paint([3.0, 8.0], 1.0), [0.5; 4]);
}

#[test]
fn hard_inset_spread_covers_whole_pixels_at_fractional_dpi() {
    for (scale, spread, pixels) in [(1.25, 1.0, 1), (1.25, 2.0, 3), (1.5, 1.0, 1), (1.5, 2.0, 3)] {
        let step = 1.0 / scale;
        let mut list = DrawList::new();
        add_quad(
            &mut list,
            Rect::new(5.25 * step, 5.25 * step, 16.0 * step, 16.0 * step),
            GREEN,
            BorderWidths::default(),
            QuadPaint::default(),
            QuadDecoration {
                shadows: [BoxShadow {
                    spread,
                    color: BLUE,
                    inset: true,
                    ..Default::default()
                }]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            1.0,
        );
        let quad = Quad::new(
            &list,
            &list.commands()[0],
            PixelSnap::new(scale, Affine2d::IDENTITY),
            [[step, 0.0], [0.0, step]],
            |_| true,
        )
        .unwrap();
        for x in 4..=21 {
            let expected = match x {
                4 | 21 => CLEAR,
                x if x < 5 + pixels || x >= 21 - pixels => BLUE.to_array(),
                _ => GREEN.to_array(),
            };
            assert_pixel(
                quad.paint([(x as f32 + 0.5) * step, 12.5 * step], 1.0),
                expected,
            );
        }
    }
}

#[test]
fn gaussian_shadows_fall_off_and_inset_blur_respects_the_padding_box() {
    let mut list = DrawList::new();
    let bounds = Rect::new(0.0, 0.0, 40.0, 32.0);
    let shadow = BoxShadow {
        color: BLUE.modulate_alpha(0.5),
        blur: 2.0,
        ..Default::default()
    };
    add_quad(
        &mut list,
        bounds,
        GREEN,
        BorderWidths::all(4.0),
        QuadPaint {
            border_color: RED,
            corners: Corners::all(6.0),
            ..Default::default()
        },
        QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            shadows: [
                shadow,
                BoxShadow {
                    inset: true,
                    spread: 1.0,
                    ..shadow
                },
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        },
        1.0,
    );
    let quad = last_quad(&list);
    let near = quad.paint([-0.5, 16.0], 1.0);
    let far = quad.paint([-3.5, 16.0], 1.0);
    assert!(near[3] > 0.15 && near[3] < 0.25 && near[3] > far[3] && far[3] > 0.0);
    assert_pixel(near, [0.0, 0.0, near[3], near[3]]);
    assert_pixel(quad.paint([3.5, 16.0], 1.0), RED.to_array());
    let edge = quad.paint([4.0, 16.0], 1.0);
    assert!(
        edge[2] > 0.15 && edge[2] < 0.2,
        "inset coverage was {edge:?}"
    );
    assert_pixel(edge, [0.5, 0.5 - edge[2], edge[2], 1.0]);
    assert_pixel(quad.paint([20.0, 16.0], 1.0), GREEN.to_array());

    add_quad(
        &mut list,
        bounds,
        Color::TRANSPARENT,
        BorderWidths::default(),
        QuadPaint::default(),
        QuadDecoration {
            shadows: [BoxShadow {
                spread: -16.0,
                ..shadow
            }]
            .into_iter()
            .collect(),
            ..Default::default()
        },
        1.0,
    );
    assert_eq!(last_quad(&list).paint([20.0, 16.0], 1.0), CLEAR);
}

#[test]
fn rectangular_clips_exclude_far_edges_and_preserve_open_axes() {
    let bounds = Rect::new(1.0, 2.0, 6.0, 3.0);
    let rect = ClipBox::rect(bounds).resolve(None);
    assert_eq!(clip_coverage(rect, [1.0, 2.0], IDENTITY), 1.0);
    assert_eq!(clip_coverage(rect, [7.0, 4.0], IDENTITY), 0.0);
    assert_eq!(clip_coverage(rect, [4.0, 5.0], IDENTITY), 0.0);
    let strip = ClipBox::padding_box(
        bounds,
        Corners::all(3.0),
        BorderWidths::default(),
        [false, true],
    )
    .resolve(None);
    assert_eq!(clip_coverage(strip, [-100.0, 4.0], IDENTITY), 1.0);
    assert_eq!(clip_coverage(strip, [-100.0, 5.0], IDENTITY), 0.0);
}

#[test]
fn transformed_polygon_coverage_uses_each_plane_normal_in_physical_pixels() {
    let vertices = [[0.0, 0.0], [8.0, 0.0], [0.0, 8.0]];
    let polygon = ClipPolygon::new(&vertices).unwrap();
    let transform = Affine2d::from_cols([2.0, 1.0], [0.5, 1.5], [24.0, 10.0]);
    let inverse = transform.inverse(0.0).unwrap();
    let [xx, xy, yx, yy, ..] = inverse.to_cols_array();
    let footprint = [[xx, xy], [yx, yy]];
    let edge = transform.point([4.0; 2]);
    let length = 4.0_f32.hypot(12.0);
    for (pixels, expected) in [
        (-0.75, 1.0),
        (-0.25, 0.75),
        (0.0, 0.5),
        (0.25, 0.25),
        (0.75, 0.0),
    ] {
        let point = inverse.point([
            edge[0] + pixels * 4.0 / length,
            edge[1] + pixels * 12.0 / length,
        ]);
        let coverage = clip_coverage(polygon.contour(), point, footprint);
        assert!(
            (coverage - expected).abs() < 1e-5,
            "coverage {coverage} at {pixels} pixels"
        );
    }
    // Coverage extends beyond the polygon's bounds along its axis-aligned local edges.
    assert_eq!(
        clip_coverage(polygon.contour(), [-0.25, 3.0], IDENTITY),
        0.25
    );

    let octagon = ClipPolygon::new(&[
        [2.0, 0.0],
        [4.0, 0.0],
        [6.0, 2.0],
        [6.0, 4.0],
        [4.0, 6.0],
        [2.0, 6.0],
        [0.0, 4.0],
        [0.0, 2.0],
    ])
    .unwrap();
    let coverage = clip_coverage(octagon.contour(), [-0.125, 1.875], IDENTITY);
    assert!((coverage - (0.5 - 0.25 / 2.0_f32.sqrt())).abs() < 1e-5);
}

#[test]
fn invalid_quad_geometry_and_opacity_do_not_paint() {
    let list = DrawList::new();
    let command = |bounds, opacity| DrawCmd::SdfQuad {
        bounds,
        fill: Color::WHITE,
        border_width: BorderWidths::default(),
        paint: None,
        opacity,
    };
    let bounds = Rect::new(0.0, 0.0, 16.0, 16.0);
    assert!(
        Quad::new(
            &list,
            &command(
                Rect {
                    width: f32::INFINITY,
                    ..bounds
                },
                1.0
            ),
            None,
            IDENTITY,
            |_| true,
        )
        .is_none()
    );
    let quad = Quad::new(&list, &command(bounds, f32::NAN), None, IDENTITY, |_| true).unwrap();
    assert_eq!(quad.paint([8.0; 2], 1.0), CLEAR);
}
