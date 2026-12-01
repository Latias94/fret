//! Shared local contours for screen paint, hit testing, and GPU clips.

use std::hash::{Hash, Hasher};

use crate::{Affine2d, BorderWidths, Corners, Rect};

/// Snaps local edges in the physical pixels of an axis-aligned surface transform.
#[derive(Debug, Clone, Copy)]
pub struct PixelSnap {
    scale: [f64; 2],
    offset: [f64; 2],
}

impl PixelSnap {
    #[inline]
    pub fn new(scale: f32, transform: Affine2d) -> Option<Self> {
        let [a, b, c, d, x, y] = transform.to_cols_array();
        let (axes, offset) = if b == 0.0 && c == 0.0 {
            ([a, d], [x, y])
        } else if a == 0.0 && d == 0.0 {
            ([b, c], [y, x])
        } else {
            return None;
        };
        if !scale.is_finite()
            || scale <= 0.0
            || axes.into_iter().any(|v| v == 0.0 || !v.is_finite())
            || offset.into_iter().any(|v| !v.is_finite())
        {
            return None;
        }
        let scale = f64::from(scale);
        Some(Self {
            scale: axes.map(|v| f64::from(v) * scale),
            offset: offset.map(|v| f64::from(v) * scale),
        })
    }

    #[must_use]
    #[inline]
    pub fn rect(self, bounds: Rect) -> Rect {
        let axis = |origin: f32, length: f32, axis: usize| {
            let end = origin + length;
            if !origin.is_finite() || !end.is_finite() || length <= 0.0 {
                return (origin, length);
            }
            let scale = self.scale[axis];
            let offset = self.offset[axis];
            let snap = |edge: f32| (f64::from(edge) * scale + offset + 0.5).floor();
            // Keep the shared far edge in layout precision before projecting to pixels.
            let (start, end) = (snap(origin), snap(end));
            (
                ((start - offset) / scale) as f32,
                ((end - start).abs().max(1.0) / scale.abs()) as f32,
            )
        };
        let (x, width) = axis(bounds.x, bounds.width, 0);
        let (y, height) = axis(bounds.y, bounds.height, 1);
        Rect::new(x, y, width, height)
    }

    #[must_use]
    #[inline]
    pub fn border(self, border: BorderWidths) -> BorderWidths {
        let [x, y] = self.scale;
        let widths = border.0;
        BorderWidths(std::array::from_fn(|i| {
            let scale = if i < 2 { x } else { y }.abs();
            let width = widths[i];
            if width.is_finite() && width > 0.0 {
                ((f64::from(width) * scale + 0.5).floor().max(1.0) / scale) as f32
            } else {
                width
            }
        }))
    }

    /// Physical pixels per local unit along each snapped axis.
    pub fn density(self) -> [f32; 2] {
        self.scale.map(|scale| scale.abs() as f32)
    }
}

/// A clip in the coordinates of the transform active when it is pushed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipShape {
    pub bounds: Rect,
    pub corners: Corners,
    border: BorderWidths,
    axes: [bool; 2],
}

impl ClipShape {
    #[must_use]
    pub const fn new(bounds: Rect, corners: Corners) -> Self {
        Self::padding_box(bounds, corners, BorderWidths::all(0.0), [true; 2])
    }

    #[must_use]
    pub const fn rect(bounds: Rect) -> Self {
        Self::new(bounds, Corners::all(0.0))
    }

    /// Inset the snapped outer box by its painted borders. An open axis forms a strip.
    #[must_use]
    #[inline]
    pub const fn padding_box(
        bounds: Rect,
        corners: Corners,
        border: BorderWidths,
        axes: [bool; 2],
    ) -> Self {
        Self {
            bounds,
            corners,
            border,
            axes,
        }
    }

    #[must_use]
    #[inline]
    pub fn resolve(self, snap: Option<PixelSnap>) -> ClipContour {
        let Self {
            mut bounds,
            corners,
            mut border,
            axes,
        } = self;
        if let Some(snap) = snap {
            bounds = snap.rect(bounds);
            border = snap.border(border);
        }
        let [left, right, top, bottom] = border.sanitized().0;
        let cap = (bounds.width.min(bounds.height) * 0.5).max(0.0);
        let mut radii = if axes == [true; 2] {
            bytemuck::cast::<_, [f32; 4]>(corners).map(|r| {
                if (12.0 * r).is_finite() {
                    r.clamp(0.0, cap)
                } else {
                    0.0
                }
            })
        } else {
            [0.0; 4]
        };
        let outer = bounds;
        let bounds = Rect::new(
            bounds.x + left,
            bounds.y + top,
            bounds.width - (left + right),
            bounds.height - (top + bottom),
        );
        let mut insets = [0; 2];
        let mut outer_bounds = None;
        let mut elliptical = false;
        if radii != [0.0; 4] {
            let widths = [left, right, top, bottom];
            if widths == [left; 4] {
                radii = radii.map(|r| (r - left).max(0.0));
            } else if bounds.width > 0.0 && bounds.height > 0.0 {
                let corner_insets = [
                    left.max(top),
                    right.max(top),
                    right.max(bottom),
                    left.max(bottom),
                ];
                if radii
                    .into_iter()
                    .zip(corner_insets)
                    .all(|(radius, inset)| radius <= inset)
                {
                    radii = [0.0; 4];
                } else {
                    // Bounds retain exact widths. Only radius deductions use the packed insets.
                    elliptical = true;
                    let [l, r, t, b] = widths.map(encode_inset);
                    insets = [l | r << 16, t | b << 16];
                    let (rx, ry) = padding_radii(radii, insets);
                    if padding_scale(bounds, rx, ry) < 1.0 {
                        outer_bounds = Some(outer);
                    }
                }
            }
        }
        ClipContour {
            bounds,
            radii,
            insets,
            axes,
            outer_bounds,
            elliptical,
        }
    }

    pub(crate) fn fingerprint(self, hash: &mut impl Hasher) {
        hash.write(bytemuck::bytes_of(&self.bounds));
        hash.write(bytemuck::bytes_of(&self.corners));
        hash.write(bytemuck::bytes_of(&self.border));
        self.axes.hash(hash);
    }
}

/// A finite, optionally open padding box and its packed elliptical contour.
#[derive(Debug, Clone, Copy)]
pub struct ClipContour {
    pub bounds: Rect,
    /// Corner bases in top-left, top-right, bottom-right, bottom-left order.
    pub radii: [f32; 4],
    /// Two pairs of half-precision deductions, left/right and top/bottom.
    pub insets: [u32; 2],
    pub axes: [bool; 2],
    outer_bounds: Option<Rect>,
    elliptical: bool,
}

impl ClipContour {
    /// Coarse bounds for the absence of a clip. Shader clip records always use finite local boxes.
    pub const UNBOUNDED: Rect = Rect::new(-1.0e15, -1.0e15, 2.0e15, 2.0e15);

    /// Asymmetric insets can leave part of an inner ellipse outside the painted outer corner.
    /// Intersect both boundaries to match the filled portion of the quad.
    pub fn outer_boundary(self) -> Option<Self> {
        Some(Self {
            bounds: self.outer_bounds?,
            outer_bounds: None,
            insets: [0; 2],
            elliptical: false,
            ..self
        })
    }

    /// Uses the inset contour calculation even when all packed deductions rounded to zero.
    pub fn is_elliptical(self) -> bool {
        self.elliptical
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        let [x, y] = self.axes;
        (x && self.bounds.width <= 0.0) || (y && self.bounds.height <= 0.0)
    }

    /// Conservative surface bounds. Re-expand an open local axis before testing each world axis.
    #[must_use]
    #[inline]
    pub fn coarse_bounds(self, transform: Affine2d) -> Rect {
        if self.axes == [true; 2] {
            return transform.bounds(self.bounds);
        }
        let [x, y] = self.axes;
        let [a, b, c, d, _, _] = transform.to_cols_array();
        let local = Rect::new(
            if x { self.bounds.x } else { 0.0 },
            if y { self.bounds.y } else { 0.0 },
            if x { self.bounds.width } else { 0.0 },
            if y { self.bounds.height } else { 0.0 },
        );
        let bounds = transform.bounds(local);
        let clip_x = (x || a == 0.0) && (y || c == 0.0);
        let clip_y = (x || b == 0.0) && (y || d == 0.0);
        Rect::new(
            if clip_x { bounds.x } else { Self::UNBOUNDED.x },
            if clip_y { bounds.y } else { Self::UNBOUNDED.y },
            if clip_x {
                bounds.width
            } else {
                Self::UNBOUNDED.width
            },
            if clip_y {
                bounds.height
            } else {
                Self::UNBOUNDED.height
            },
        )
    }

    pub fn contains(self, point: [f32; 2]) -> bool {
        self.contains_point(point)
            && self
                .outer_boundary()
                .is_none_or(|outer| outer.contains_point(point))
    }

    /// Tests a local rectangle against the padding box and its rounded corner cutouts.
    pub fn intersects_rect(self, rect: Rect) -> bool {
        self.intersects_local_rect(rect)
            && self
                .outer_boundary()
                .is_none_or(|outer| outer.intersects_local_rect(rect))
    }

    fn intersects_local_rect(self, rect: Rect) -> bool {
        let Some(visible) = self.coarse_bounds(Affine2d::IDENTITY).intersection(rect) else {
            return false;
        };
        if self.radii == [0.0; 4] {
            return true;
        }
        let (rx, ry) = padding_radii(self.radii, self.insets);
        let scale = padding_scale(self.bounds, rx, ry);
        let right = visible.x + visible.width - self.bounds.x;
        let bottom = visible.y + visible.height - self.bounds.y;
        let left = self.bounds.x + self.bounds.width - visible.x;
        let top = self.bounds.y + self.bounds.height - visible.y;
        let dx = [right, left, left, right];
        let dy = [bottom, bottom, top, top];
        (0..4).all(|i| {
            let (x, y) = (rx[i] * scale, ry[i] * scale);
            dx[i] >= x || dy[i] >= y || (1.0 - dx[i] / x).powi(2) + (1.0 - dy[i] / y).powi(2) < 1.0
        })
    }

    fn contains_point(self, [x, y]: [f32; 2]) -> bool {
        let Rect {
            x: left,
            y: top,
            width,
            height,
        } = self.bounds;
        let (x, y) = (x - left, y - top);
        if self.is_empty()
            || self.axes[0] && !(0.0..=width).contains(&x)
            || self.axes[1] && !(0.0..=height).contains(&y)
        {
            return false;
        }
        if self.radii == [0.0; 4] {
            return true;
        }
        let (rx, ry) = padding_radii(self.radii, self.insets);
        let factor = padding_scale(self.bounds, rx, ry);
        let dx = [x, width - x, width - x, x];
        let dy = [y, y, height - y, height - y];
        (0..4).all(|i| {
            let (rx, ry) = (rx[i] * factor, ry[i] * factor);
            if dx[i] >= rx || dy[i] >= ry {
                return true;
            }
            let (x, y) = (1.0 - dx[i] / rx, 1.0 - dy[i] / ry);
            x * x + y * y <= 1.0
        })
    }
}

fn padding_radii(radii: [f32; 4], [lr, tb]: [u32; 2]) -> ([f32; 4], [f32; 4]) {
    let [left, right, top, bottom] = [lr, lr >> 16, tb, tb >> 16].map(decode_inset);
    let horizontal = [left, right, right, left];
    let vertical = [top, top, bottom, bottom];
    (
        std::array::from_fn(|i| (radii[i] - horizontal[i]).max(0.0)),
        std::array::from_fn(|i| (radii[i] - vertical[i]).max(0.0)),
    )
}

fn padding_scale(bounds: Rect, rx: [f32; 4], ry: [f32; 4]) -> f32 {
    (bounds.width / (rx[0] + rx[1]).max(rx[2] + rx[3]).max(1e-20))
        .min(bounds.height / (ry[0] + ry[3]).max(ry[1] + ry[2]).max(1e-20))
        .min(1.0)
}

// Keep these conversions in sync with fret_encode_inset and fret_decode_inset in WGSL.
// Round down so an unscaled inner ellipse stays within the painted outer corner.
fn encode_inset(width: f32) -> u32 {
    let bits = (width.to_bits() & 0x7fff_ffff).min(0x477f_e000);
    let exponent = bits >> 23;
    match exponent {
        0..=102 => 0,
        103..=112 => ((bits & 0x7f_ffff) | 0x80_0000) >> (126 - exponent),
        _ => (bits - (112 << 23)) >> 13,
    }
}

fn decode_inset(bits: u32) -> f32 {
    let bits = bits & 0xffff;
    let value = if bits == 0 {
        0
    } else if bits < 0x0400 {
        let shift = bits.leading_zeros() - 21;
        ((113 - shift) << 23) | (((bits << shift) & 0x03ff) << 13)
    } else {
        (bits << 13) + (112 << 23)
    };
    f32::from_bits(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_insets_round_down_and_saturate() {
        assert_eq!(encode_inset(-0.0), 0);
        assert_eq!(encode_inset(f32::MAX), 0x7bff);
        assert_eq!(decode_inset(0x7bff), 65504.0);
        assert_eq!(decode_inset(0x3c00), 1.0);
        assert_eq!(decode_inset(0x0400), 2.0_f32.powi(-14));
        assert_eq!(decode_inset(0x0001), 2.0_f32.powi(-24));
        for bits in 1..=0x7bff {
            let a = decode_inset(bits - 1);
            let b = decode_inset(bits);
            assert!(a < b);
            assert_eq!(encode_inset(b), bits);
            assert_eq!(encode_inset(b.next_down()), bits - 1);
        }
    }

    #[test]
    fn asymmetric_clip_only_retains_the_contours_it_needs() {
        let bounds = Rect::new(0.0, 0.0, 48.0, 40.0);
        let resolve = |widths, radius| {
            ClipShape::padding_box(
                bounds,
                Corners::all(radius),
                BorderWidths(widths),
                [true; 2],
            )
            .resolve(None)
        };
        let sharp = resolve([8.0, 9.0, 0.0, 3.0], 6.0);
        assert_eq!(sharp.radii, [0.0; 4]);
        assert_eq!(sharp.insets, [0; 2]);
        assert!(sharp.outer_boundary().is_none());
        assert!(sharp.contains([8.0, 0.0]));

        let width = 8.0 + 5.0 / 1024.0;
        let sharp_fractional = resolve([width, width, 0.0, 0.0], width);
        assert_eq!(sharp_fractional.radii, [0.0; 4]);
        assert!(sharp_fractional.contains([width, 0.0]));

        let rounded_fractional = resolve([width, 0.0, 0.0, 0.0], 8.0 + 1.0 / 128.0);
        assert!(rounded_fractional.outer_boundary().is_none());
        assert!(!rounded_fractional.contains([width, 0.0]));
        assert!(rounded_fractional.contains([9.0, 0.0]));

        let rounded = resolve([3.0, 2.0, 1.0, 0.0], 8.0);
        assert!(rounded.outer_boundary().is_none());
        assert!(!rounded.contains([3.0, 1.0]));

        let squeezed = resolve([31.0, 0.0, 0.0, 4.0], 20.0);
        assert_eq!(squeezed.outer_boundary().unwrap().bounds, bounds);
    }
}
