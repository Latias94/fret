//! Screen-space snapping, transform bounds, and glyph raster coordinates.

use fret_render::{NineSliceInsets, Rect};

use crate::atlas::{GlyphRaster, MAX_GLYPH_Q4};

use super::{Bounds, IDENTITY, Matrix};

/// Computes a top-left orthographic matrix for `ScreenOverlay` and `Offscreen` surfaces.
pub fn ortho_projection(width: f32, height: f32) -> Matrix {
    let w = width.max(1.0);
    let h = height.max(1.0);
    [
        [2.0 / w, 0.0, 0.0, 0.0],
        [0.0, -2.0 / h, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 1.0],
    ]
}

#[derive(Clone, Copy)]
pub(super) struct ScreenSnapContext {
    scale: [f64; 2],
    offset: [f64; 2],
}

impl ScreenSnapContext {
    pub(super) fn for_transform(scale: f32, transform: Matrix) -> Option<Self> {
        let [x, y, _, offset] = transform;
        if !affine_xy(transform) {
            return None;
        }
        let (factors, translations) = if x[1] == 0.0 && y[0] == 0.0 {
            ([x[0], y[1]], [offset[0], offset[1]])
        } else if x[0] == 0.0 && y[1] == 0.0 {
            ([x[1], y[0]], [offset[1], offset[0]])
        } else {
            return None;
        };
        if factors.into_iter().any(|v| v == 0.0 || !v.is_finite())
            || translations.into_iter().any(|v| !v.is_finite())
        {
            return None;
        }
        let scale = f64::from(scale);
        Some(Self {
            scale: factors.map(|v| f64::from(v) * scale),
            offset: translations.map(|v| f64::from(v) * scale),
        })
    }

    pub(super) fn rect(self, bounds: Rect) -> Rect {
        let axis = |origin: f32, length: f32, i: usize| {
            let end = origin + length;
            if !origin.is_finite() || !end.is_finite() || length <= 0.0 {
                return (origin, length);
            }
            let scale = self.scale[i];
            let offset = self.offset[i];
            let snap = |edge: f32| (f64::from(edge) * scale + offset + 0.5).floor();
            // Form the far edge in layout precision so adjacent authored bounds share it.
            let start = snap(origin);
            let end = snap(end);
            (
                ((start - offset) / scale) as f32,
                ((end - start).abs().max(1.0) / scale.abs()) as f32,
            )
        };
        let (x, width) = axis(bounds.x, bounds.width, 0);
        let (y, height) = axis(bounds.y, bounds.height, 1);
        Rect::new(x, y, width, height)
    }

    pub(super) fn border(self, mut border: NineSliceInsets) -> NineSliceInsets {
        let hairline = |width: f32, scale: f64| {
            let scale = scale.abs();
            if width.is_finite() && width > 0.0 {
                ((f64::from(width) * scale + 0.5).floor().max(1.0) / scale) as f32
            } else {
                width
            }
        };
        let [x, y] = self.scale;
        [border.left, border.right] = [border.left, border.right].map(|v| hairline(v, x));
        [border.top, border.bottom] = [border.top, border.bottom].map(|v| hairline(v, y));
        border
    }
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
        // A projective quad can cross the near plane. Keep a conservative clip and ordering bound.
        return None;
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
    let x = ((left * scale).floor() as u32).min(pixel_width);
    let y = ((top * scale).floor() as u32).min(pixel_height);
    let right = ((right * scale).ceil() as u32).min(pixel_width);
    let bottom = ((bottom * scale).ceil() as u32).min(pixel_height);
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
