//! Screen-space snapping, transform bounds, and glyph raster coordinates.

use fret_render::{Affine2d, Homography2d, PixelSnap};

use crate::atlas::{GlyphRaster, MAX_GLYPH_Q4};

use super::{Bounds, IDENTITY, Matrix};

/// Computes a top-left orthographic matrix for `ScreenOverlay` and `Offscreen` surfaces.
pub fn ortho_projection(width: f32, height: f32) -> Matrix {
    // A cropped layer can span one physical pixel and a fraction of a logical pixel.
    let extent = |value: f32| {
        if value > 0.0 {
            value.max(f32::MIN_POSITIVE)
        } else {
            1.0
        }
    };
    let [w, h] = [width, height].map(extent);
    [
        [2.0 / w, 0.0, 0.0, 0.0],
        [0.0, -2.0 / h, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 1.0],
    ]
}

pub(super) fn screen_plane(mut projection: Matrix) -> Matrix {
    projection[2][2] = 0.0;
    projection
}

pub(super) fn planar_affine(matrix: Matrix) -> Option<Affine2d> {
    let [x, y, _, offset] = matrix;
    affine_xy(matrix)
        .then(|| Affine2d::from_cols([x[0], x[1]], [y[0], y[1]], [offset[0], offset[1]]))
}

pub(super) fn screen_snap(scale: f32, matrix: Matrix) -> Option<PixelSnap> {
    PixelSnap::new(scale, planar_affine(matrix)?)
}

fn translation_xy(matrix: Matrix) -> Option<[f32; 2]> {
    let [x, y, z, translation] = matrix;
    (x == IDENTITY[0]
        && y == IDENTITY[1]
        && z == IDENTITY[2]
        && translation[3] == 1.0
        && translation.into_iter().all(f32::is_finite))
    .then_some([translation[0], translation[1]])
}

pub(super) fn affine_xy(transform: Matrix) -> bool {
    transform[0][3] == 0.0 && transform[1][3] == 0.0 && transform[3][3] == 1.0
}

pub(super) fn transformed_bounds(bounds: Bounds, transform: Matrix) -> Option<Bounds> {
    if bounds.is_empty() {
        return Some(bounds);
    }
    if !affine_xy(transform) {
        let [left, top] = bounds.min;
        let [right, bottom] = bounds.max;
        return projected_bounds(
            [[left, top], [left, bottom], [right, top], [right, bottom]],
            transform,
        );
    }
    let [x, y] = bounds.min;
    let [right, bottom] = bounds.max;
    let origin = |axis| transform[3][axis] + transform[0][axis] * x + transform[1][axis] * y;
    let span_x = |axis| transform[0][axis] * (right - x);
    let span_y = |axis| transform[1][axis] * (bottom - y);
    Some(Bounds {
        min: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).min(0.0) + span_y(axis).min(0.0)
        }),
        max: std::array::from_fn(|axis| {
            origin(axis) + span_x(axis).max(0.0) + span_y(axis).max(0.0)
        }),
    })
}

pub(super) fn projected_bounds(
    points: impl IntoIterator<Item = [f32; 2]>,
    transform: Matrix,
) -> Option<Bounds> {
    let homography = Homography2d::from_mat4_z0(transform);
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in points {
        for (axis, edge) in homography.point(point)?.into_iter().enumerate() {
            min[axis] = min[axis].min(edge);
            max[axis] = max[axis].max(edge);
        }
    }
    Some(Bounds { min, max })
}

/// Uses `fallback` when a visible projection overflows the finite bounds representation.
pub(super) fn visible_projected_bounds(
    local: Bounds,
    transform: Matrix,
    fallback: Bounds,
) -> Option<Bounds> {
    let homography = Homography2d::from_mat4_z0(transform);
    if let Some(bounds) = homography.bounds(local.as_rect()) {
        return Some(Bounds::from_rect(bounds));
    }
    if !homography.0.iter().flatten().all(|value| value.is_finite()) {
        return None;
    }
    let [x, y, offset] = homography.0.map(|column| f64::from(column[2]));
    let far_edge = |axis: usize, coefficient| {
        f64::from(if coefficient >= 0.0 {
            local.max[axis]
        } else {
            local.min[axis]
        })
    };
    let max_w = x * far_edge(0, x) + y * far_edge(1, y) + offset;
    (max_w > f64::from(1e-4_f32)).then_some(fallback)
}

pub(super) fn glyph_raster(scale: f32, transform: Matrix, world_space: bool) -> GlyphRaster {
    let mut raster = GlyphRaster {
        scale,
        zoom: 1.0,
        offset: [0.0; 2],
        snap: false,
    };
    if affine_xy(transform) {
        let [x, y, ..] = transform;
        let zoom = x[0].hypot(x[1]).max(y[0].hypot(y[1]));
        if zoom.is_finite() && zoom != 1.0 {
            let octave = zoom.clamp(0.25, f32::from(MAX_GLYPH_Q4)).log2();
            raster.zoom = ((octave * 4.0).round() * 0.25).exp2();
        }
    }
    if let Some(offset) = translation_xy(transform).filter(|_| !world_space && raster.zoom == 1.0) {
        raster.offset = offset.map(|v| v * scale);
        raster.snap = true;
    }
    raster
}

pub(super) fn material_scissor(
    clip: Bounds,
    scale: f32,
    [pixel_width, pixel_height]: [u32; 2],
) -> Option<[u32; 4]> {
    if clip.is_empty() {
        return None;
    }
    let [left, top, right, bottom] = clip.as_array();
    // Match the shader's half-open bounds at physical pixel centers. This also avoids
    // opening a neighboring column when a snapped edge round-trips through logical units.
    let edge = |value| (f64::from(value) * f64::from(scale) - 0.5).ceil() as u32;
    let x = edge(left).min(pixel_width);
    let y = edge(top).min(pixel_height);
    let right = edge(right).min(pixel_width);
    let bottom = edge(bottom).min(pixel_height);
    (x < right && y < bottom).then(|| [x, y, right - x, bottom - y])
}

pub(super) fn mul(a: Matrix, b: Matrix) -> Matrix {
    b.map(|column| {
        std::array::from_fn(|row| {
            a[0][row] * column[0]
                + a[1][row] * column[1]
                + a[2][row] * column[2]
                + a[3][row] * column[3]
        })
    })
}

#[cfg(test)]
#[test]
fn w2a_screen_plane_suppresses_depth_only() {
    let mut projection = ortho_projection(100.0, 50.0);
    projection[2] = [0.1, 0.2, 3.0, -0.01];
    assert_eq!(screen_plane(projection)[2], [0.1, 0.2, 0.0, -0.01]);
    let mut local = IDENTITY;
    local[3][2] = 20.0;
    assert_eq!(
        mul(screen_plane(ortho_projection(100.0, 50.0)), local)[3][2],
        0.0
    );
    assert_eq!(mul(ortho_projection(100.0, 50.0), local)[3][2], 20.0);
}
